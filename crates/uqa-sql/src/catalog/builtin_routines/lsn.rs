//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` log position I/O, operators and type support routines.

use super::{strict_scalar as routine, BuiltinRoutineCatalogEntry};
use crate::{
    ast::ExpressionPseudoType,
    catalog::{operators::OperandType, type_metadata::INTERNAL_OID},
};

const LSN: i64 = OperandType::LogSequenceNumber as i64;
const BOOL: i64 = OperandType::Bool as i64;
const NUMERIC: i64 = OperandType::Numeric as i64;
const INT8: i64 = OperandType::Int8 as i64;
const CSTRING: i64 = ExpressionPseudoType::CString as i64;

pub(crate) const INPUT: BuiltinRoutineCatalogEntry =
    routine(LSN_IO.input, "pg_lsn_in", &[CSTRING], LSN, "i", false);
pub(crate) const OUTPUT: BuiltinRoutineCatalogEntry =
    routine(LSN_IO.output, "pg_lsn_out", &[LSN], CSTRING, "i", false);
pub(crate) const LESS: BuiltinRoutineCatalogEntry =
    routine(3231, "pg_lsn_lt", &[LSN, LSN], BOOL, "i", true);
pub(crate) const LESS_EQUAL: BuiltinRoutineCatalogEntry =
    routine(3232, "pg_lsn_le", &[LSN, LSN], BOOL, "i", true);
pub(crate) const EQUAL: BuiltinRoutineCatalogEntry =
    routine(3233, "pg_lsn_eq", &[LSN, LSN], BOOL, "i", true);
pub(crate) const GREATER_EQUAL: BuiltinRoutineCatalogEntry =
    routine(3234, "pg_lsn_ge", &[LSN, LSN], BOOL, "i", true);
pub(crate) const GREATER: BuiltinRoutineCatalogEntry =
    routine(3235, "pg_lsn_gt", &[LSN, LSN], BOOL, "i", true);
pub(crate) const NOT_EQUAL: BuiltinRoutineCatalogEntry =
    routine(3236, "pg_lsn_ne", &[LSN, LSN], BOOL, "i", true);
pub(crate) const DIFFERENCE: BuiltinRoutineCatalogEntry =
    routine(3237, "pg_lsn_mi", &[LSN, LSN], NUMERIC, "i", false);
const RECEIVE: BuiltinRoutineCatalogEntry = routine(
    LSN_IO.receive,
    "pg_lsn_recv",
    &[INTERNAL_OID],
    LSN,
    "i",
    false,
);
pub(crate) const SEND: BuiltinRoutineCatalogEntry = routine(
    LSN_IO.send,
    "pg_lsn_send",
    &[LSN],
    OperandType::Bytea as i64,
    "i",
    false,
);
pub(crate) const COMPARE: BuiltinRoutineCatalogEntry = routine(
    3251,
    "pg_lsn_cmp",
    &[LSN, LSN],
    OperandType::Int4 as i64,
    "i",
    true,
);
pub(crate) const HASH: BuiltinRoutineCatalogEntry = routine(
    3252,
    "pg_lsn_hash",
    &[LSN],
    OperandType::Int4 as i64,
    "i",
    false,
);
pub(crate) const HASH_EXTENDED: BuiltinRoutineCatalogEntry =
    routine(3413, "pg_lsn_hash_extended", &[LSN, INT8], INT8, "i", false);
pub(crate) const LARGER: BuiltinRoutineCatalogEntry =
    routine(4187, "pg_lsn_larger", &[LSN, LSN], LSN, "i", false);
pub(crate) const SMALLER: BuiltinRoutineCatalogEntry =
    routine(4188, "pg_lsn_smaller", &[LSN, LSN], LSN, "i", false);
pub(crate) const ADD: BuiltinRoutineCatalogEntry =
    routine(5022, "pg_lsn_pli", &[LSN, NUMERIC], LSN, "i", false);
pub(crate) const ADD_TO_NUMERIC: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    source: "",
    ..routine(5023, "numeric_pl_pg_lsn", &[NUMERIC, LSN], LSN, "i", false)
};
pub(crate) const SUBTRACT: BuiltinRoutineCatalogEntry =
    routine(5024, "pg_lsn_mii", &[LSN, NUMERIC], LSN, "i", false);
pub(crate) const FROM_NUMERIC: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    source: "numeric_pg_lsn",
    ..routine(6103, "pg_lsn", &[NUMERIC], LSN, "i", false)
};

use crate::catalog::type_metadata::LSN_IO;
pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    INPUT,
    OUTPUT,
    LESS,
    LESS_EQUAL,
    EQUAL,
    GREATER_EQUAL,
    GREATER,
    NOT_EQUAL,
    DIFFERENCE,
    RECEIVE,
    SEND,
    COMPARE,
    HASH,
    HASH_EXTENDED,
    LARGER,
    SMALLER,
    ADD,
    ADD_TO_NUMERIC,
    SUBTRACT,
    FROM_NUMERIC,
];
