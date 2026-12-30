//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Date and time calls that share a SQL name and differ by signature.

use super::BuiltinRoutineCatalogEntry;
use crate::ast::FunctionBinding;

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum DateTimeOperation {
    SymbolicInterval,
    SymbolicIntervalAtMidnight,
    TransactionIDDistance,
    Bin,
    Epoch,
    ParseTimestamp,
    ParseDate,
}

#[derive(Clone, Copy)]
pub(crate) struct DateTimeSignature {
    pub(crate) operation: DateTimeOperation,
    pub(crate) entry: BuiltinRoutineCatalogEntry,
}

macro_rules! datetime_routines {
    ($($id:ident => ($operation:ident, $oid:literal, $name:literal, $inputs:expr, $output:literal, $volatility:literal, $source:literal $(, $parallel:literal)?)),+ $(,)?) => {
        $(pub(crate) const $id: DateTimeSignature = DateTimeSignature {
            operation: DateTimeOperation::$operation,
            entry: BuiltinRoutineCatalogEntry {
                source: $source,
                $(parallel: $parallel,)?
                ..super::strict_scalar($oid, $name, $inputs, $output, $volatility, false)
            },
        };)+
        const SIGNATURES: &[DateTimeSignature] = &[$($id),+];
        pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[$($id.entry),+];
    };
}

datetime_routines! {
    AGE => (SymbolicInterval, 2058, "age", &[1114,1114], 1186, "i", "timestamp_age"),
    AGE_ZONED => (SymbolicInterval, 1199, "age", &[1184,1184], 1186, "i", "timestamptz_age"),
    AGE_TODAY => (SymbolicIntervalAtMidnight, 2059, "age", &[1114], 1186, "s", ""),
    AGE_TODAY_ZONED => (SymbolicIntervalAtMidnight, 1386, "age", &[1184], 1186, "s", ""),
    AGE_XID => (TransactionIDDistance, 1181, "age", &[28], 23, "s", "xid_age", "r"),
    BIN => (Bin, 6177, "date_bin", &[1186,1114,1114], 1114, "i", "timestamp_bin"),
    BIN_ZONED => (Bin, 6178, "date_bin", &[1186,1184,1184], 1184, "i", "timestamptz_bin"),
    EPOCH => (Epoch, 1158, "to_timestamp", &[701], 1184, "i", "float8_timestamptz"),
    PARSE_TIMESTAMP => (ParseTimestamp, 1778, "to_timestamp", &[25,25], 1184, "s", "to_timestamp"),
    PARSE_DATE => (ParseDate, 1780, "to_date", &[25,25], 1082, "s", "to_date"),
}

impl DateTimeSignature {
    fn select(local: &str, arity: usize) -> Option<Self> {
        SIGNATURES
            .iter()
            .find(|s| s.entry.name == local && s.entry.argument_types.len() == arity)
            .copied()
    }

    pub(crate) fn unbound(
        name: &str,
        arity: usize,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<Self>, crate::SQLError> {
        super::with_catalog_name(name, control, |local| Ok(Self::select(local, arity)))
    }

    pub(crate) fn for_call(
        name: &str,
        binding: Option<&FunctionBinding>,
        arity: usize,
    ) -> Option<Self> {
        super::operation_for_call(
            name,
            binding,
            |oid| SIGNATURES.iter().find(|s| s.entry.oid == oid).copied(),
            |name| super::lookup_catalog_name(name, |local| Self::select(local, arity)),
        )
    }
}
