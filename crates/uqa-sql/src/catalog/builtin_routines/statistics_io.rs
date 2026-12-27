//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 statistics type identities and their `pg_proc` entries are one declaration.

use super::{strict_scalar, BuiltinRoutineCatalogEntry};
use crate::{
    ast::{ExpressionPseudoType, StatisticsKind},
    catalog::{operators::OperandType, type_metadata::INTERNAL_OID},
};

pub(crate) const fn input_routine(kind: StatisticsKind) -> BuiltinRoutineCatalogEntry {
    strict_scalar(
        kind.routines().input,
        kind.routine_names()[0],
        &[ExpressionPseudoType::CString as i64],
        kind.type_oid(),
        "i",
        false,
    )
}
pub(crate) const fn output_routine(kind: StatisticsKind) -> BuiltinRoutineCatalogEntry {
    strict_scalar(
        kind.routines().output,
        kind.routine_names()[1],
        kind.argument_types(),
        ExpressionPseudoType::CString as i64,
        "i",
        false,
    )
}
pub(crate) const fn send_routine(kind: StatisticsKind) -> BuiltinRoutineCatalogEntry {
    strict_scalar(
        kind.routines().send,
        kind.routine_names()[3],
        kind.argument_types(),
        OperandType::Bytea as i64,
        "s",
        false,
    )
}
pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    input_routine(StatisticsKind::NDistinct),
    output_routine(StatisticsKind::NDistinct),
    strict_scalar(
        StatisticsKind::NDistinct.routines().receive,
        StatisticsKind::NDistinct.routine_names()[2],
        &[INTERNAL_OID],
        StatisticsKind::NDistinct.type_oid(),
        "s",
        false,
    ),
    send_routine(StatisticsKind::NDistinct),
    input_routine(StatisticsKind::Dependencies),
    output_routine(StatisticsKind::Dependencies),
    strict_scalar(
        StatisticsKind::Dependencies.routines().receive,
        StatisticsKind::Dependencies.routine_names()[2],
        &[INTERNAL_OID],
        StatisticsKind::Dependencies.type_oid(),
        "s",
        false,
    ),
    send_routine(StatisticsKind::Dependencies),
    input_routine(StatisticsKind::MCV),
    output_routine(StatisticsKind::MCV),
    strict_scalar(
        StatisticsKind::MCV.routines().receive,
        StatisticsKind::MCV.routine_names()[2],
        &[INTERNAL_OID],
        StatisticsKind::MCV.type_oid(),
        "s",
        false,
    ),
    send_routine(StatisticsKind::MCV),
    crate::catalog::record_function::CatalogRecord::MCVListItems.entry(),
];
