//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Set-returning series and unnest declarations with their planner support identities.

use super::BuiltinRoutineCatalogEntry;

const fn routine(
    oid: i64,
    name: &'static str,
    source: &'static str,
    argument_types: &'static [i64],
    return_type: i64,
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        oid,
        name,
        kind: "f",
        strict: true,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type,
        argument_types,
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source,
    }
}

/// The procedure selected for a table or value call. The array syntax can
/// also supply several independent inputs before overload resolution.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum UnnestFunction {
    Array,
    Multirange,
    Lexemes,
}

impl UnnestFunction {
    pub const NAME: &'static str = "unnest";
    pub const LEXEME_COLUMNS: [&'static str; 3] = ["lexeme", "positions", "weights"];

    pub(crate) fn lexeme_types() -> &'static [crate::ColumnType] {
        use crate::ColumnType::{Array, SmallInteger, Text};
        static TYPES: std::sync::LazyLock<
            [crate::ColumnType; UnnestFunction::LEXEME_COLUMNS.len()],
        > = std::sync::LazyLock::new(|| {
            [Text, Array(Box::new(SmallInteger)), Array(Box::new(Text))]
        });
        &*TYPES
    }

    pub const fn entry(self) -> BuiltinRoutineCatalogEntry {
        use crate::ast::ExpressionPseudoType;
        use crate::catalog::operators::OperandType as Type;
        match self {
            Self::Array => routine(
                2331,
                Self::NAME,
                "array_unnest",
                &[Type::AnyArray as i64],
                Type::AnyElement as i64,
            ),
            Self::Multirange => routine(
                1293,
                Self::NAME,
                "multirange_unnest",
                &[ExpressionPseudoType::AnyMultiRange as i64],
                ExpressionPseudoType::AnyRange as i64,
            ),
            Self::Lexemes => BuiltinRoutineCatalogEntry {
                argument_names: const {
                    &[
                        Type::TsVector.catalog_name(),
                        Self::LEXEME_COLUMNS[0],
                        Self::LEXEME_COLUMNS[1],
                        Self::LEXEME_COLUMNS[2],
                    ]
                },
                ..routine(
                    3322,
                    Self::NAME,
                    "tsvector_unnest",
                    &[Type::TsVector as i64],
                    Type::Record as i64,
                )
            },
        }
    }

    pub(super) const fn by_oid(oid: i64) -> Option<Self> {
        if oid == Self::Array.entry().oid {
            Some(Self::Array)
        } else if oid == Self::Multirange.entry().oid {
            Some(Self::Multirange)
        } else if oid == Self::Lexemes.entry().oid {
            Some(Self::Lexemes)
        } else {
            None
        }
    }

    pub fn for_call(name: &str, binding: Option<&crate::ast::FunctionBinding>) -> Option<Self> {
        super::operation_for_call(name, binding, Self::by_oid, |identity| {
            super::lookup_catalog_name(identity, |local| {
                (local == Self::NAME).then_some(Self::Array)
            })
        })
    }
}

pub const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    routine(
        1066,
        "generate_series",
        "generate_series_step_int4",
        &[23, 23, 23],
        23,
    ),
    routine(
        1067,
        "generate_series",
        "generate_series_int4",
        &[23, 23],
        23,
    ),
    routine(
        1068,
        "generate_series",
        "generate_series_step_int8",
        &[20, 20, 20],
        20,
    ),
    routine(
        1069,
        "generate_series",
        "generate_series_int8",
        &[20, 20],
        20,
    ),
    UnnestFunction::Multirange.entry(),
    UnnestFunction::Array.entry(),
    UnnestFunction::Lexemes.entry(),
    routine(
        3996,
        "array_unnest_support",
        "array_unnest_support",
        &[2281],
        2281,
    ),
    routine(
        3994,
        "generate_series_int4_support",
        "generate_series_int4_support",
        &[2281],
        2281,
    ),
    routine(
        3995,
        "generate_series_int8_support",
        "generate_series_int8_support",
        &[2281],
        2281,
    ),
];
