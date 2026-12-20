//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` text search parser and dictionary support functions.

use super::{strict_scalar, BuiltinRoutineCatalogEntry};

const INIT: &[i64] = &[2281];
const LEXIZE: &[i64] = &[2281, 2281, 2281, 2281];

pub(super) const TOKEN_TYPES_BY_OID: i64 = 3713;
pub(super) const TOKEN_TYPES_BY_NAME: i64 = 3714;

pub(super) const fn token_types(oid: i64) -> bool {
    matches!(oid, TOKEN_TYPES_BY_OID | TOKEN_TYPES_BY_NAME)
}

pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    BuiltinRoutineCatalogEntry {
        argument_names: &["parser_oid", "tokid", "alias", "description"],
        source: "ts_token_type_byid",
        ..strict_scalar(TOKEN_TYPES_BY_OID, "ts_token_type", &[26], 2249, "i", false)
    },
    BuiltinRoutineCatalogEntry {
        argument_names: &["parser_name", "tokid", "alias", "description"],
        source: "ts_token_type_byname",
        ..strict_scalar(
            TOKEN_TYPES_BY_NAME,
            "ts_token_type",
            &[25],
            2249,
            "s",
            false,
        )
    },
    strict_scalar(3717, "prsd_start", &[2281, 23], 2281, "i", false),
    strict_scalar(
        3718,
        "prsd_nexttoken",
        &[2281, 2281, 2281],
        2281,
        "i",
        false,
    ),
    strict_scalar(3719, "prsd_end", INIT, 2278, "i", false),
    strict_scalar(3720, "prsd_headline", &[2281, 2281, 3615], 2281, "i", false),
    strict_scalar(3721, "prsd_lextype", INIT, 2281, "i", false),
    strict_scalar(3725, "dsimple_init", INIT, 2281, "i", false),
    strict_scalar(3726, "dsimple_lexize", LEXIZE, 2281, "i", false),
    strict_scalar(3728, "dsynonym_init", INIT, 2281, "i", false),
    strict_scalar(3729, "dsynonym_lexize", LEXIZE, 2281, "i", false),
    strict_scalar(3731, "dispell_init", INIT, 2281, "i", false),
    strict_scalar(3732, "dispell_lexize", LEXIZE, 2281, "i", false),
    strict_scalar(3740, "thesaurus_init", INIT, 2281, "i", false),
    strict_scalar(3741, "thesaurus_lexize", LEXIZE, 2281, "i", false),
    BuiltinRoutineCatalogEntry {
        parallel: "u",
        ..strict_scalar(13_232, "dsnowball_init", INIT, 2281, "v", false)
    },
    BuiltinRoutineCatalogEntry {
        parallel: "u",
        ..strict_scalar(13_233, "dsnowball_lexize", LEXIZE, 2281, "v", false)
    },
];
