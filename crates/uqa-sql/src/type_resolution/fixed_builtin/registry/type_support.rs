//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordinary overloads use the argument and result identities declared by their catalog procedure.

use super::{overloads, Declaration, Signature};
use crate::{
    ast::{ColumnType, FunctionDispatch, StatisticsKind, TypeSupportOperation},
    catalog::{
        builtin_routines::{
            lsn, BuiltinRoutineCatalogEntry, BPCHAR_HASH, BPCHAR_HASH_EXTENDED, BYTEA_HASH,
            BYTEA_HASH_EXTENDED, BYTEA_SEND, CID_EQUAL, CID_INPUT, CID_OUTPUT, CID_SEND, INT2_HASH,
            INT2_HASH_EXTENDED, INT4_HASH, INT4_HASH_EXTENDED, INT4_SEND, INT8_HASH,
            INT8_HASH_EXTENDED, JSONB_HASH, JSONB_HASH_EXTENDED, NUMERIC_HASH,
            NUMERIC_HASH_EXTENDED, TEXT_HASH, TEXT_HASH_EXTENDED, TID_COMPARE, TID_EQUAL,
            TID_GREATER, TID_GREATER_EQUAL, TID_HASH, TID_HASH_EXTENDED, TID_INPUT, TID_LARGER,
            TID_LESS, TID_LESS_EQUAL, TID_NOT_EQUAL, TID_OUTPUT, TID_SEND, TID_SMALLER,
        },
        type_metadata::builtin_scalar_type,
    },
};
use std::sync::LazyLock;

fn signature_type(oid: i64) -> ColumnType {
    let oid = u32::try_from(oid).expect("bootstrap type OID");
    builtin_scalar_type(oid)
        .cloned()
        .expect("native type support signature")
}

macro_rules! declaration {
    ($entry:expr, $operation:ident) => {{
        const ROUTINE: BuiltinRoutineCatalogEntry = $entry;
        Declaration {
            names: &[ROUTINE.name],
            overloads: || {
                const ARITY: usize = ROUTINE.argument_types.len();
                static TYPES: LazyLock<[ColumnType; ARITY]> = LazyLock::new(|| {
                    std::array::from_fn(|i| signature_type(ROUTINE.argument_types[i]))
                });
                static SIGNATURES: LazyLock<[Signature; 1]> = LazyLock::new(|| {
                    let operation = TypeSupportOperation::$operation;
                    let oid = match operation {
                        TypeSupportOperation::Input
                        | TypeSupportOperation::FromNumeric
                        | TypeSupportOperation::AddOffset => ROUTINE.return_type,
                        _ => ROUTINE.argument_types[0],
                    };
                    let dispatch = FunctionDispatch::TypeSupport {
                        operation,
                        type_oid: u32::try_from(oid).expect("bootstrap type OID"),
                    };
                    [Signature::new(&*TYPES, signature_type(ROUTINE.return_type))
                        .with_dispatch(dispatch)]
                });
                overloads!(&*SIGNATURES, 1)
            },
        }
    }};
}

pub(super) const DECLARATIONS: &[Declaration] = &[
    declaration!(BYTEA_SEND, Send),
    declaration!(INT4_SEND, Send),
    declaration!(
        crate::catalog::builtin_routines::statistics_io::input_routine(StatisticsKind::NDistinct),
        Input
    ),
    declaration!(
        crate::catalog::builtin_routines::statistics_io::output_routine(StatisticsKind::NDistinct),
        Output
    ),
    declaration!(
        crate::catalog::builtin_routines::statistics_io::send_routine(StatisticsKind::NDistinct),
        Send
    ),
    declaration!(
        crate::catalog::builtin_routines::statistics_io::input_routine(
            StatisticsKind::Dependencies
        ),
        Input
    ),
    declaration!(
        crate::catalog::builtin_routines::statistics_io::output_routine(
            StatisticsKind::Dependencies
        ),
        Output
    ),
    declaration!(
        crate::catalog::builtin_routines::statistics_io::send_routine(StatisticsKind::Dependencies),
        Send
    ),
    declaration!(
        crate::catalog::builtin_routines::statistics_io::input_routine(StatisticsKind::MCV),
        Input
    ),
    declaration!(
        crate::catalog::builtin_routines::statistics_io::output_routine(StatisticsKind::MCV),
        Output
    ),
    declaration!(
        crate::catalog::builtin_routines::statistics_io::send_routine(StatisticsKind::MCV),
        Send
    ),
    declaration!(CID_INPUT, Input),
    declaration!(CID_OUTPUT, Output),
    declaration!(CID_SEND, Send),
    declaration!(CID_EQUAL, Equal),
    declaration!(lsn::INPUT, Input),
    declaration!(lsn::OUTPUT, Output),
    declaration!(lsn::LESS, Less),
    declaration!(lsn::LESS_EQUAL, LessEqual),
    declaration!(lsn::EQUAL, Equal),
    declaration!(lsn::GREATER_EQUAL, GreaterEqual),
    declaration!(lsn::GREATER, Greater),
    declaration!(lsn::NOT_EQUAL, NotEqual),
    declaration!(lsn::DIFFERENCE, Difference),
    declaration!(lsn::SEND, Send),
    declaration!(lsn::COMPARE, Compare),
    declaration!(lsn::HASH, Hash),
    declaration!(lsn::HASH_EXTENDED, ExtendedHash),
    declaration!(lsn::LARGER, Larger),
    declaration!(lsn::SMALLER, Smaller),
    declaration!(lsn::ADD, AddOffset),
    declaration!(lsn::ADD_TO_NUMERIC, AddOffset),
    declaration!(lsn::SUBTRACT, SubtractOffset),
    declaration!(lsn::FROM_NUMERIC, FromNumeric),
    declaration!(TID_INPUT, Input),
    declaration!(TID_OUTPUT, Output),
    declaration!(TID_SEND, Send),
    declaration!(TID_EQUAL, Equal),
    declaration!(TID_NOT_EQUAL, NotEqual),
    declaration!(TID_LESS, Less),
    declaration!(TID_LESS_EQUAL, LessEqual),
    declaration!(TID_GREATER, Greater),
    declaration!(TID_GREATER_EQUAL, GreaterEqual),
    declaration!(TID_COMPARE, Compare),
    declaration!(TID_SMALLER, Smaller),
    declaration!(TID_LARGER, Larger),
    declaration!(TEXT_HASH, Hash),
    declaration!(INT4_HASH_EXTENDED, ExtendedHash),
    declaration!(INT2_HASH_EXTENDED, ExtendedHash),
    declaration!(INT8_HASH_EXTENDED, ExtendedHash),
    declaration!(TEXT_HASH_EXTENDED, ExtendedHash),
    declaration!(INT2_HASH, Hash),
    declaration!(INT4_HASH, Hash),
    declaration!(INT8_HASH, Hash),
    declaration!(BPCHAR_HASH_EXTENDED, ExtendedHash),
    declaration!(BPCHAR_HASH, Hash),
    declaration!(BYTEA_HASH, Hash),
    declaration!(BYTEA_HASH_EXTENDED, ExtendedHash),
    declaration!(JSONB_HASH, Hash),
    declaration!(JSONB_HASH_EXTENDED, ExtendedHash),
    declaration!(NUMERIC_HASH, Hash),
    declaration!(NUMERIC_HASH_EXTENDED, ExtendedHash),
    declaration!(TID_HASH, Hash),
    declaration!(TID_HASH_EXTENDED, ExtendedHash),
];
