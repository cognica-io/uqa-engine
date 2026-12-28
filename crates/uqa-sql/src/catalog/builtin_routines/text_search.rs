//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` text search parser and dictionary support functions.

use super::{strict_scalar, BuiltinRoutineCatalogEntry};
use crate::catalog::operators::OperandType;
use crate::catalog::text_search::{
    DEFAULT_PARSER, ISPELL_TEMPLATE, SIMPLE_TEMPLATE, SNOWBALL_TEMPLATE, SYNONYM_TEMPLATE,
    THESAURUS_TEMPLATE,
};

const INIT: &[i64] = &[2281];
const LEXIZE: &[i64] = &[2281, 2281, 2281, 2281];

pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    crate::catalog::record_function::CatalogRecord::ParserTokensByOID.entry(),
    crate::catalog::record_function::CatalogRecord::ParserTokensByName.entry(),
    strict_scalar(
        DEFAULT_PARSER.start,
        "prsd_start",
        &[2281, 23],
        2281,
        "i",
        false,
    ),
    strict_scalar(
        DEFAULT_PARSER.token,
        "prsd_nexttoken",
        &[2281, 2281, 2281],
        2281,
        "i",
        false,
    ),
    strict_scalar(DEFAULT_PARSER.end, "prsd_end", INIT, 2278, "i", false),
    strict_scalar(
        DEFAULT_PARSER.headline,
        "prsd_headline",
        &[2281, 2281, OperandType::TSQuery as i64],
        2281,
        "i",
        false,
    ),
    strict_scalar(
        DEFAULT_PARSER.lex_type,
        "prsd_lextype",
        INIT,
        2281,
        "i",
        false,
    ),
    strict_scalar(
        SIMPLE_TEMPLATE.init as i64,
        "dsimple_init",
        INIT,
        2281,
        "i",
        false,
    ),
    strict_scalar(
        SIMPLE_TEMPLATE.lexize as i64,
        "dsimple_lexize",
        LEXIZE,
        2281,
        "i",
        false,
    ),
    strict_scalar(
        SYNONYM_TEMPLATE.init as i64,
        "dsynonym_init",
        INIT,
        2281,
        "i",
        false,
    ),
    strict_scalar(
        SYNONYM_TEMPLATE.lexize as i64,
        "dsynonym_lexize",
        LEXIZE,
        2281,
        "i",
        false,
    ),
    strict_scalar(
        ISPELL_TEMPLATE.init as i64,
        "dispell_init",
        INIT,
        2281,
        "i",
        false,
    ),
    strict_scalar(
        ISPELL_TEMPLATE.lexize as i64,
        "dispell_lexize",
        LEXIZE,
        2281,
        "i",
        false,
    ),
    strict_scalar(
        THESAURUS_TEMPLATE.init as i64,
        "thesaurus_init",
        INIT,
        2281,
        "i",
        false,
    ),
    strict_scalar(
        THESAURUS_TEMPLATE.lexize as i64,
        "thesaurus_lexize",
        LEXIZE,
        2281,
        "i",
        false,
    ),
    BuiltinRoutineCatalogEntry {
        parallel: "u",
        ..strict_scalar(
            SNOWBALL_TEMPLATE.init as i64,
            "dsnowball_init",
            INIT,
            2281,
            "v",
            false,
        )
    },
    BuiltinRoutineCatalogEntry {
        parallel: "u",
        ..strict_scalar(
            SNOWBALL_TEMPLATE.lexize as i64,
            "dsnowball_lexize",
            LEXIZE,
            2281,
            "v",
            false,
        )
    },
];
