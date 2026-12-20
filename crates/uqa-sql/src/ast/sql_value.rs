//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL value functions retain their parser identity even when several
//! spellings read the same clock or session value.

use super::ColumnType;
use pg_query::protobuf::SqlValueFunctionOp as Op;
use serde::{Deserialize, Serialize};

// The parser's protobuf enum adds an unspecified value before the PostgreSQL
// operation codes. Store the PostgreSQL code in node trees and catalog images.
const FIRST: i32 = Op::SvfopCurrentDate as i32;

macro_rules! value_functions {
    (
        $($unit:ident, $parser:ident, $name:literal, $ty:ident;)*
        @precision
        $($clock:ident, $plain:ident, $specified:ident, $label:literal, $base:ident, $modified:ident;)*
    ) => {
        #[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
        pub enum SQLValueExpression {
            $($unit,)*
            $($clock(Option<u32>),)*
        }

        impl SQLValueExpression {
            pub(crate) fn from_parser(op: Op, modifier: i32) -> Option<Self> {
                Some(match op {
                    $(Op::$parser => Self::$unit,)*
                    $(Op::$plain => Self::$clock(None),
                      Op::$specified => Self::$clock(Some(u32::try_from(modifier).ok()?.min(uqa_core::TemporalValue::FRACTIONAL_DIGITS))),)*
                    _ => return None,
                })
            }

            pub(crate) fn keyword(name: &str) -> Option<Self> {
                match name {
                    $($name => Some(Self::$unit),)*
                    $($label => Some(Self::$clock(None)),)*
                    _ => None,
                }
            }

            pub(crate) fn name(self) -> &'static str {
                match self {
                    $(Self::$unit => $name,)*
                    $(Self::$clock(_) => $label,)*
                }
            }

            pub(crate) fn ty(self) -> ColumnType {
                match self {
                    $(Self::$unit => ColumnType::$ty,)*
                    $(Self::$clock(None) => ColumnType::$base,
                      Self::$clock(Some(precision)) => ColumnType::$modified(precision),)*
                }
            }

            pub(crate) fn catalog(self) -> (u8, i32) {
                let (op, modifier) = match self {
                    $(Self::$unit => (Op::$parser, -1),)*
                    $(Self::$clock(None) => (Op::$plain, -1),
                      Self::$clock(Some(n)) => (Op::$specified, i32::try_from(n).expect("clock precision")),)*
                };
                (u8::try_from(op as i32 - FIRST).expect("SQL value opcode"), modifier)
            }

            pub(crate) fn stored_clock(tag: &str, precision: Option<u32>) -> Option<Self> {
                if precision.is_some_and(|n| n > uqa_core::TemporalValue::FRACTIONAL_DIGITS) {
                    return None;
                }
                match tag {
                    $(stringify!($clock) => Some(Self::$clock(precision)),)*
                    _ => None,
                }
            }
        }
    };
}

value_functions! {
    CurrentDate, SvfopCurrentDate, "current_date", Date;
    CurrentRole, SvfopCurrentRole, "current_role", Name;
    CurrentUser, SvfopCurrentUser, "current_user", Name;
    User, SvfopUser, "user", Name;
    SessionUser, SvfopSessionUser, "session_user", Name;
    CurrentCatalog, SvfopCurrentCatalog, "current_catalog", Name;
    CurrentSchema, SvfopCurrentSchema, "current_schema", Name;
    @precision
    CurrentTime, SvfopCurrentTime, SvfopCurrentTimeN, "current_time", TimeTz, TimeTzPrecision;
    CurrentTimestamp, SvfopCurrentTimestamp, SvfopCurrentTimestampN, "current_timestamp", TimestampTz, TimestampTzPrecision;
    LocalTime, SvfopLocaltime, SvfopLocaltimeN, "localtime", Time, TimePrecision;
    LocalTimestamp, SvfopLocaltimestamp, SvfopLocaltimestampN, "localtimestamp", Timestamp, TimestampPrecision;
}

impl SQLValueExpression {
    pub(crate) fn from_catalog(code: u8, modifier: i32) -> Option<Self> {
        let op = Op::try_from(i32::from(code) + FIRST).ok()?;
        let value = Self::from_parser(op, modifier)?;
        (value.catalog() == (code, modifier)).then_some(value)
    }

    pub(crate) fn implementation(self) -> &'static str {
        match self {
            Self::User | Self::CurrentRole => Self::CurrentUser.name(),
            Self::CurrentCatalog => "current_database",
            _ => self.name(),
        }
    }
}
