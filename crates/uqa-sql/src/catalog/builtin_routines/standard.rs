//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL-standard call forms use the same procedure declarations for overload
//! selection, SQL spelling and `pg_proc`. The grammar determines whether a call
//! was written in SQL syntax. Its selected signature determines the spelling.

use super::BuiltinRoutineCatalogEntry;
use crate::ast::{FunctionBinding, FunctionCallSyntax};

#[derive(Clone, Copy)]
pub(crate) struct StandardFunction {
    pub(crate) syntax: FunctionCallSyntax,
    pub(crate) entry: BuiltinRoutineCatalogEntry,
}

macro_rules! declarations {
    ($($id:ident => ($syntax:ident, $oid:literal, $name:literal, $inputs:expr, $output:literal, $volatility:literal, $strict:literal, $source:literal)),+ $(,)?) => {
        $(pub(crate) const $id: StandardFunction = StandardFunction {
            syntax: FunctionCallSyntax::$syntax,
            entry: BuiltinRoutineCatalogEntry {
                strict: $strict,
                source: $source,
                ..super::strict_scalar($oid, $name, $inputs, $output, $volatility, false)
            },
        };)+
        const SIGNATURES: &[StandardFunction] = &[$($id),+];
        pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[$($id.entry),+];
    };
}

declarations! {
    XML_EXISTS => (XMLExists, 2614, "xmlexists", &[25, 142], 16, "i", true, "xmlexists"),
    TRIM_TEXT_TEXT => (TrimBoth, 884, "btrim", &[25, 25], 25, "i", true, "btrim"),
    TRIM_TEXT => (TrimBoth, 885, "btrim", &[25], 25, "i", true, "btrim1"),
    TRIM_BYTEA_BYTEA => (TrimBoth, 2015, "btrim", &[17, 17], 17, "i", true, "byteatrim"),
    TRIM_LEADING_TEXT_TEXT => (TrimLeading, 875, "ltrim", &[25, 25], 25, "i", true, "ltrim"),
    TRIM_LEADING_TEXT => (TrimLeading, 881, "ltrim", &[25], 25, "i", true, "ltrim1"),
    TRIM_LEADING_BYTEA_BYTEA => (TrimLeading, 6195, "ltrim", &[17, 17], 17, "i", true, "bytealtrim"),
    OVERLAPS_TIMETZ_TIMETZ_TIMETZ_TIMETZ => (Overlaps, 1271, "overlaps", &[1266, 1266, 1266, 1266], 16, "i", false, "overlaps_timetz"),
    OVERLAPS_TIMESTAMPTZ_TIMESTAMPTZ_TIMESTAMPTZ_TIMESTAMPTZ => (Overlaps, 1304, "overlaps", &[1184, 1184, 1184, 1184], 16, "i", false, "overlaps_timestamp"),
    OVERLAPS_TIMESTAMPTZ_INTERVAL_TIMESTAMPTZ_INTERVAL => (Overlaps, 1305, "overlaps", &[1184, 1186, 1184, 1186], 16, "s", false, ""),
    OVERLAPS_TIMESTAMPTZ_TIMESTAMPTZ_TIMESTAMPTZ_INTERVAL => (Overlaps, 1306, "overlaps", &[1184, 1184, 1184, 1186], 16, "s", false, ""),
    OVERLAPS_TIMESTAMPTZ_INTERVAL_TIMESTAMPTZ_TIMESTAMPTZ => (Overlaps, 1307, "overlaps", &[1184, 1186, 1184, 1184], 16, "s", false, ""),
    OVERLAPS_TIME_TIME_TIME_TIME => (Overlaps, 1308, "overlaps", &[1083, 1083, 1083, 1083], 16, "i", false, "overlaps_time"),
    OVERLAPS_TIME_INTERVAL_TIME_INTERVAL => (Overlaps, 1309, "overlaps", &[1083, 1186, 1083, 1186], 16, "i", false, ""),
    OVERLAPS_TIME_TIME_TIME_INTERVAL => (Overlaps, 1310, "overlaps", &[1083, 1083, 1083, 1186], 16, "i", false, ""),
    OVERLAPS_TIME_INTERVAL_TIME_TIME => (Overlaps, 1311, "overlaps", &[1083, 1186, 1083, 1083], 16, "i", false, ""),
    OVERLAPS_TIMESTAMP_TIMESTAMP_TIMESTAMP_TIMESTAMP => (Overlaps, 2041, "overlaps", &[1114, 1114, 1114, 1114], 16, "i", false, "overlaps_timestamp"),
    OVERLAPS_TIMESTAMP_INTERVAL_TIMESTAMP_INTERVAL => (Overlaps, 2042, "overlaps", &[1114, 1186, 1114, 1186], 16, "i", false, ""),
    OVERLAPS_TIMESTAMP_TIMESTAMP_TIMESTAMP_INTERVAL => (Overlaps, 2043, "overlaps", &[1114, 1114, 1114, 1186], 16, "i", false, ""),
    OVERLAPS_TIMESTAMP_INTERVAL_TIMESTAMP_TIMESTAMP => (Overlaps, 2044, "overlaps", &[1114, 1186, 1114, 1114], 16, "i", false, ""),
    OVERLAY_BYTEA_BYTEA_INT_INT => (Overlay, 749, "overlay", &[17, 17, 23, 23], 17, "i", true, "byteaoverlay"),
    OVERLAY_BYTEA_BYTEA_INT => (Overlay, 752, "overlay", &[17, 17, 23], 17, "i", true, "byteaoverlay_no_len"),
    OVERLAY_TEXT_TEXT_INT_INT => (Overlay, 1404, "overlay", &[25, 25, 23, 23], 25, "i", true, "textoverlay"),
    OVERLAY_TEXT_TEXT_INT => (Overlay, 1405, "overlay", &[25, 25, 23], 25, "i", true, "textoverlay_no_len"),
    OVERLAY_BIT_BIT_INT_INT => (Overlay, 3030, "overlay", &[1560, 1560, 23, 23], 1560, "i", true, "bitoverlay"),
    OVERLAY_BIT_BIT_INT => (Overlay, 3031, "overlay", &[1560, 1560, 23], 1560, "i", true, "bitoverlay_no_len"),
    COLLATION_FOR_ANY => (CollationFor, 3162, "pg_collation_for", &[2276], 25, "s", false, "pg_collation_for"),
    POSITION_TEXT_TEXT => (Position, 849, "position", &[25, 25], 23, "i", true, "textpos"),
    POSITION_BIT_BIT => (Position, 1698, "position", &[1560, 1560], 23, "i", true, "bitposition"),
    POSITION_BYTEA_BYTEA => (Position, 2014, "position", &[17, 17], 23, "i", true, "byteapos"),
    TRIM_TRAILING_TEXT_TEXT => (TrimTrailing, 876, "rtrim", &[25, 25], 25, "i", true, "rtrim"),
    TRIM_TRAILING_TEXT => (TrimTrailing, 882, "rtrim", &[25], 25, "i", true, "rtrim1"),
    TRIM_TRAILING_BYTEA_BYTEA => (TrimTrailing, 6196, "rtrim", &[17, 17], 17, "i", true, "byteartrim"),
    SUBSTRING_TEXT_INT_INT => (Substring, 936, "substring", &[25, 23, 23], 25, "i", true, "text_substr"),
    SUBSTRING_TEXT_INT => (Substring, 937, "substring", &[25, 23], 25, "i", true, "text_substr_no_len"),
    SUBSTRING_BIT_INT_INT => (Substring, 1680, "substring", &[1560, 23, 23], 1560, "i", true, "bitsubstr"),
    SUBSTRING_BIT_INT => (Substring, 1699, "substring", &[1560, 23], 1560, "i", true, "bitsubstr_no_len"),
    SUBSTRING_BYTEA_INT_INT => (Substring, 2012, "substring", &[17, 23, 23], 17, "i", true, "bytea_substr"),
    SUBSTRING_BYTEA_INT => (Substring, 2013, "substring", &[17, 23], 17, "i", true, "bytea_substr_no_len"),
    SUBSTRING_PATTERN => (Ordinary, 2073, "substring", &[25, 25], 25, "i", true, "textregexsubstr"),
    SUBSTRING_SIMILAR => (SimilarSubstring, 2074, "substring", &[25, 25, 25], 25, "i", true, ""),
    SYSTEM_USER => (SystemUser, 6311, "system_user", &[], 25, "s", true, "system_user"),
    TIME_ZONE_INTERVAL_TIMESTAMPTZ => (TimeZone, 1026, "timezone", &[1186, 1184], 1114, "i", true, "timestamptz_izone"),
    TIME_ZONE_TEXT_TIMESTAMPTZ => (TimeZone, 1159, "timezone", &[25, 1184], 1114, "i", true, "timestamptz_zone"),
    TIME_ZONE_TEXT_TIMETZ => (TimeZone, 2037, "timezone", &[25, 1266], 1266, "s", true, "timetz_zone"),
    TIME_ZONE_INTERVAL_TIMETZ => (TimeZone, 2038, "timezone", &[1186, 1266], 1266, "i", true, "timetz_izone"),
    TIME_ZONE_TEXT_TIMESTAMP => (TimeZone, 2069, "timezone", &[25, 1114], 1184, "i", true, "timestamp_zone"),
    TIME_ZONE_INTERVAL_TIMESTAMP => (TimeZone, 2070, "timezone", &[1186, 1114], 1184, "i", true, "timestamp_izone"),
    TIME_ZONE_TIMESTAMPTZ => (TimeZone, 6334, "timezone", &[1184], 1114, "s", true, "timestamptz_at_local"),
    TIME_ZONE_TIMESTAMP => (TimeZone, 6335, "timezone", &[1114], 1184, "s", true, "timestamp_at_local"),
    TIME_ZONE_TIMETZ => (TimeZone, 6336, "timezone", &[1266], 1266, "s", true, "timetz_at_local"),
}

impl StandardFunction {
    pub(crate) fn by_oid(oid: i64) -> Option<Self> {
        SIGNATURES.iter().find(|s| s.entry.oid == oid).copied()
    }

    pub(crate) fn for_call(
        name: &str,
        binding: Option<&FunctionBinding>,
        arity: usize,
    ) -> Option<Self> {
        super::operation_for_call(name, binding, Self::by_oid, |identity| {
            super::lookup_catalog_name(identity, |local| {
                SIGNATURES
                    .iter()
                    .find(|s| s.entry.name == local && s.entry.argument_types.len() == arity)
                    .copied()
            })
        })
    }

    pub(crate) fn native(
        name: &str,
        binding: Option<&FunctionBinding>,
        arity: usize,
    ) -> Option<Self> {
        Self::for_call(name, binding, arity).filter(|function| {
            !matches!(
                function.syntax,
                FunctionCallSyntax::CollationFor
                    | FunctionCallSyntax::Ordinary
                    | FunctionCallSyntax::SimilarSubstring
            )
        })
    }

    pub(crate) fn parsed(local: &str) -> Option<FunctionCallSyntax> {
        // Only the grammar is known before analysis. In particular, FROM/FOR
        // may resolve to integer offsets or a SQL regular expression.
        SIGNATURES
            .iter()
            .find(|s| {
                s.entry.name == local
                    && s.syntax.is_sql_syntax()
                    && s.syntax != FunctionCallSyntax::SimilarSubstring
            })
            .map(|s| s.syntax)
    }
}
