//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog identities of SQL type-introspection routines.

use super::{strict_scalar, BuiltinRoutineCatalogEntry};

pub const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    BuiltinRoutineCatalogEntry {
        oid: 1619,
        name: "pg_typeof",
        kind: "f",
        strict: false,
        volatility: "s",
        parallel: "s",
        leakproof: false,
        return_type: 2206,
        argument_types: &[2276],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "pg_typeof",
    },
    BuiltinRoutineCatalogEntry {
        source: "PG_char_to_encoding",
        ..strict_scalar(1264, "pg_char_to_encoding", &[19], 23, "s", false)
    },
    BuiltinRoutineCatalogEntry {
        source: "PG_encoding_to_char",
        ..strict_scalar(1597, "pg_encoding_to_char", &[23], 19, "s", false)
    },
];
