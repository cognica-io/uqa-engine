//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 `anyenum` I/O, comparison, ordering, hashing and aggregate routines.

use super::BuiltinRoutineCatalogEntry;
use crate::ast::EnumFunctionOperation;
use crate::catalog::operators::OperandType;

const ANY_ENUM: i64 = OperandType::AnyEnum as i64;

const fn function(
    oid: i64,
    name: &'static str,
    strict: bool,
    volatility: &'static str,
    return_type: i64,
    argument_types: &'static [i64],
    source: &'static str,
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        oid,
        name,
        kind: "f",
        strict,
        volatility,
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

// The same catalog declaration selects the typed operation for unbound
// syntax and identifies which operator procedures need a concrete enum.
macro_rules! support {
    ($($op:ident => ($oid:literal, $name:literal, $strict:literal, $volatility:literal,
        $result:expr, $types:expr $(, $source:literal)?),)*) => {
        pub const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
            function(3506, "enum_in", true, "s", ANY_ENUM, &[2275, 26], "enum_in"),
            function(3507, "enum_out", true, "s", 2275, &[ANY_ENUM], "enum_out"),
            function(3532, "enum_recv", true, "s", ANY_ENUM, &[2281, 26], "enum_recv"),
            function(3533, "enum_send", true, "s", 17, &[ANY_ENUM], "enum_send"),
            $(function($oid, $name, $strict, $volatility, $result, $types,
                support!(@source $name $(, $source)?)),)*
        ];

        impl EnumFunctionOperation {
            pub(crate) const fn by_oid(oid: i64) -> Option<Self> {
                match oid { $($oid => Some(Self::$op),)* _ => None }
            }

            #[must_use]
            pub const fn label(self) -> &'static str {
                match self { $(Self::$op => concat!("pg_catalog.", $name),)* }
            }

            #[must_use]
            pub const fn is_strict(self) -> bool {
                match self { $(Self::$op => $strict,)* }
            }

            #[must_use]
            pub const fn enum_argument_count(self) -> usize {
                let types: &[i64] = match self { $(Self::$op => $types,)* };
                let mut index = 0;
                while index < types.len() && types[index] == ANY_ENUM {
                    index += 1;
                }
                index
            }
        }
    };
    (@source $name:literal) => { $name };
    (@source $name:literal, $source:literal) => { $source };
}

support! {
    ExtendedHash => (3414, "hashenumextended", true, "i", 20, &[ANY_ENUM, 20]),
    Equal => (3508, "enum_eq", true, "i", 16, &[ANY_ENUM, ANY_ENUM]),
    NotEqual => (3509, "enum_ne", true, "i", 16, &[ANY_ENUM, ANY_ENUM]),
    Less => (3510, "enum_lt", true, "i", 16, &[ANY_ENUM, ANY_ENUM]),
    Greater => (3511, "enum_gt", true, "i", 16, &[ANY_ENUM, ANY_ENUM]),
    LessEqual => (3512, "enum_le", true, "i", 16, &[ANY_ENUM, ANY_ENUM]),
    GreaterEqual => (3513, "enum_ge", true, "i", 16, &[ANY_ENUM, ANY_ENUM]),
    Compare => (3514, "enum_cmp", true, "i", 23, &[ANY_ENUM, ANY_ENUM]),
    Hash => (3515, "hashenum", true, "i", 23, &[ANY_ENUM]),
    Smaller => (3524, "enum_smaller", true, "i", ANY_ENUM, &[ANY_ENUM, ANY_ENUM]),
    Larger => (3525, "enum_larger", true, "i", ANY_ENUM, &[ANY_ENUM, ANY_ENUM]),
    First => (3528, "enum_first", false, "s", ANY_ENUM, &[ANY_ENUM]),
    Last => (3529, "enum_last", false, "s", ANY_ENUM, &[ANY_ENUM]),
    BoundedRange => (3530, "enum_range", false, "s", 2277, &[ANY_ENUM, ANY_ENUM], "enum_range_bounds"),
    Range => (3531, "enum_range", false, "s", 2277, &[ANY_ENUM], "enum_range_all"),
}
