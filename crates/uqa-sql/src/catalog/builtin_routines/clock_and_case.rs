//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 clock and text case-conversion routine identities.

use super::BuiltinRoutineCatalogEntry;

pub(super) const fn routine(
    oid: i64,
    name: &'static str,
    volatility: &'static str,
    return_type: i64,
    argument_types: &'static [i64],
    source: &'static str,
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        source,
        ..super::strict_scalar(oid, name, argument_types, return_type, volatility, false)
    }
}

pub const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    TIME_OF_DAY,
    routine(870, "lower", "i", 25, &[25], "lower"),
    routine(871, "upper", "i", 25, &[25], "upper"),
    routine(872, "initcap", "i", 25, &[25], "initcap"),
    routine(875, "ltrim", "i", 25, &[25, 25], "ltrim"),
    routine(876, "rtrim", "i", 25, &[25, 25], "rtrim"),
    routine(881, "ltrim", "i", 25, &[25], "ltrim1"),
    routine(882, "rtrim", "i", 25, &[25], "rtrim1"),
    routine(884, "btrim", "i", 25, &[25, 25], "btrim"),
    routine(885, "btrim", "i", 25, &[25], "btrim1"),
    routine(1610, "pi", "i", 701, &[], "dpi"),
    routine(
        320,
        "width_bucket",
        "i",
        23,
        &[701, 701, 701, 23],
        "width_bucket_float8",
    ),
    routine(
        2170,
        "width_bucket",
        "i",
        23,
        &[1700, 1700, 1700, 23],
        "width_bucket_numeric",
    ),
    routine(1622, "repeat", "i", 25, &[25, 23], "repeat"),
    routine(2087, "replace", "i", 25, &[25, 25, 25], "replace_text"),
    NOW,
    TRANSACTION,
    STATEMENT,
    CLOCK,
    RANDOM,
];

const TIME_OF_DAY: BuiltinRoutineCatalogEntry =
    routine(274, "timeofday", "v", 25, &[], "timeofday");
const NOW: BuiltinRoutineCatalogEntry = routine(1299, "now", "s", 1184, &[], "now");
const TRANSACTION: BuiltinRoutineCatalogEntry =
    routine(2647, "transaction_timestamp", "s", 1184, &[], "now");
const STATEMENT: BuiltinRoutineCatalogEntry = routine(
    2648,
    "statement_timestamp",
    "s",
    1184,
    &[],
    "statement_timestamp",
);
const CLOCK: BuiltinRoutineCatalogEntry =
    routine(2649, "clock_timestamp", "v", 1184, &[], "clock_timestamp");
const RANDOM: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 1598,
    name: "random",
    kind: "f",
    strict: true,
    volatility: "v",
    parallel: "r",
    leakproof: false,
    return_type: 701,
    argument_types: &[],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "drandom",
};

/// Zero-argument procedures that read a clock or the session's random stream.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum SessionValue {
    Transaction,
    Statement,
    Clock,
    TimeOfDay,
    Random,
}

impl SessionValue {
    const SIGNATURES: &[(Self, BuiltinRoutineCatalogEntry)] = &[
        (Self::Transaction, NOW),
        (Self::Transaction, TRANSACTION),
        (Self::Statement, STATEMENT),
        (Self::Clock, CLOCK),
        (Self::TimeOfDay, TIME_OF_DAY),
        (Self::Random, RANDOM),
    ];

    pub(crate) fn for_call(
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
    ) -> Option<Self> {
        Self::signature(name, binding).map(|(op, _)| *op)
    }

    pub(crate) fn signature(
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
    ) -> Option<&'static (Self, BuiltinRoutineCatalogEntry)> {
        super::operation_for_call(
            name,
            binding,
            |oid| Self::SIGNATURES.iter().find(|(_, entry)| entry.oid == oid),
            |name| {
                super::lookup_catalog_name(name, |local| {
                    Self::SIGNATURES
                        .iter()
                        .find(|(_, entry)| entry.name == local)
                })
            },
        )
    }
}
