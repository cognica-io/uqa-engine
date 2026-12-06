//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Text output routines and their `PostgreSQL` procedure declarations.

use super::BuiltinRoutineCatalogEntry;

use serde::{Deserialize, Serialize};

#[derive(Debug, Clone, Copy, PartialEq, Eq, Hash, Serialize, Deserialize)]
pub enum TextOutputFunction {
    Concat,
    ConcatWithSeparator,
    Format,
}

const CONCAT: i64 = 3058;
const CONCAT_WS: i64 = 3059;
const FORMAT_VARIADIC: i64 = 3539;
const FORMAT: i64 = 3540;

impl TextOutputFunction {
    pub fn named(name: &str) -> Option<Self> {
        let local = crate::semantics::builtin_function_dispatch_name(name);
        super::bootstrap_routines_named(&local)
            .iter()
            .find_map(|entry| Self::by_oid(entry.oid))
    }

    pub const fn by_oid(oid: i64) -> Option<Self> {
        match oid {
            CONCAT => Some(Self::Concat),
            CONCAT_WS => Some(Self::ConcatWithSeparator),
            FORMAT | FORMAT_VARIADIC => Some(Self::Format),
            _ => None,
        }
    }

    pub const fn name(self) -> &'static str {
        match self {
            Self::Concat => "concat",
            Self::ConcatWithSeparator => "concat_ws",
            Self::Format => "format",
        }
    }
}

const fn declaration(
    oid: i64,
    operation: TextOutputFunction,
    argument_types: &'static [i64],
    source: &'static str,
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        oid,
        name: operation.name(),
        kind: "f",
        strict: false,
        volatility: "s",
        parallel: "s",
        leakproof: false,
        return_type: 25,
        argument_types,
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source,
    }
}

pub const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    declaration(CONCAT, TextOutputFunction::Concat, &[2276], "text_concat"),
    declaration(
        CONCAT_WS,
        TextOutputFunction::ConcatWithSeparator,
        &[25, 2276],
        "text_concat_ws",
    ),
    declaration(
        FORMAT_VARIADIC,
        TextOutputFunction::Format,
        &[25, 2276],
        "text_format",
    ),
    declaration(FORMAT, TextOutputFunction::Format, &[25], "text_format_nv"),
];
