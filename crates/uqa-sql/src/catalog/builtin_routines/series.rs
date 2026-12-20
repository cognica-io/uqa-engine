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

/// Declare each series overload with its planner support procedure. The same
/// identity selects the catalog's set cardinality and support relationship.
#[derive(Debug, Clone, Copy)]
pub struct SeriesFunction {
    pub entry: BuiltinRoutineCatalogEntry,
}

impl SeriesFunction {
    pub const NAME: &'static str = "generate_series";

    pub fn recognizes(name: &str, binding: Option<&crate::ast::FunctionBinding>) -> bool {
        super::operation_for_call(
            name,
            binding,
            |oid| Self::by_oid(oid).map(|_| ()),
            |identity| {
                super::lookup_catalog_name(identity, |local| (local == Self::NAME).then_some(()))
            },
        )
        .is_some()
    }

    pub fn selected(
        binding: Option<&crate::ast::FunctionBinding>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<Self>, crate::SQLError> {
        let Some(binding) =
            binding.filter(|b| b.builtin && b.object_id.is_none() && b.resolution_error.is_none())
        else {
            return Ok(None);
        };
        let oid = match binding.builtin_oid {
            Some(oid) => oid,
            None if !binding.argument_types.is_empty()
                && Self::recognizes(&binding.name, Some(binding)) =>
            {
                let Some(oid) =
                    super::declaration_oid(&binding.name, &binding.argument_types, control)?
                else {
                    return Ok(None);
                };
                oid
            }
            None => return Ok(None),
        };
        Ok(Self::by_oid(i64::from(oid.get())))
    }

    pub(crate) fn accepts_arity(count: usize) -> bool {
        ROUTINES
            .iter()
            .any(|entry| Self::by_oid(entry.oid).is_some() && entry.argument_types.len() == count)
    }
}

macro_rules! series {
    ($($support:literal, $name:literal => {
        $($id:ident = $oid:literal, $source:literal, $arguments:expr, $result:literal, $volatility:literal;)+
    })+) => {
        impl SeriesFunction {
            $($(pub const $id: Self = Self {
                entry: BuiltinRoutineCatalogEntry {
                    volatility: $volatility,
                    ..routine($oid, Self::NAME, $source, $arguments, $result)
                }
            };)+)+

            pub const fn by_oid(oid: i64) -> Option<Self> {
                match oid {
                    $($($oid => Some(Self::$id),)+)+
                    _ => None,
                }
            }
        }

        pub(super) const fn support(oid: i64) -> Option<i64> {
            match oid {
                $($($oid)|+ => Some($support),)+
                _ => None,
            }
        }

        pub const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
            $($(SeriesFunction::$id.entry,)+
            routine($support, $name, $name, &[2281], 2281),)+
            UnnestFunction::Multirange.entry(),
            UnnestFunction::Array.entry(),
            UnnestFunction::Lexemes.entry(),
            routine(3996, "array_unnest_support", "array_unnest_support", &[2281], 2281),
        ];
    };
}

series! {
    3994, "generate_series_int4_support" => {
        INTEGER_STEP = 1066, "generate_series_step_int4", &[23, 23, 23], 23, "i";
        INTEGER = 1067, "generate_series_int4", &[23, 23], 23, "i";
    }
    3995, "generate_series_int8_support" => {
        BIGINT_STEP = 1068, "generate_series_step_int8", &[20, 20, 20], 20, "i";
        BIGINT = 1069, "generate_series_int8", &[20, 20], 20, "i";
    }
    6357, "generate_series_numeric_support" => {
        NUMERIC_STEP = 3259, "generate_series_step_numeric", &[1700, 1700, 1700], 1700, "i";
        NUMERIC = 3260, "generate_series_numeric", &[1700, 1700], 1700, "i";
    }
    6354, "generate_series_timestamp_support" => {
        TIMESTAMP = 938, "generate_series_timestamp", &[1114, 1114, 1186], 1114, "i";
        TIMESTAMPTZ = 939, "generate_series_timestamptz", &[1184, 1184, 1186], 1184, "s";
        TIMESTAMPTZ_ZONE = 6274, "generate_series_timestamptz_at_zone", &[1184, 1184, 1186, 25], 1184, "i";
    }
}
