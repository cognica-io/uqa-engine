//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bootstrap operator procedures share the kernels chosen by operator syntax.

use super::{BuiltinOperator, OperatorKind, OPERATORS};
use crate::{
    ast::{BinaryOp, FunctionDispatch, NumericOperator},
    compiler::OperatorLowering,
};
use std::{collections::BTreeMap, num::NonZeroU32, sync::LazyLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kernel {
    Binary(BinaryOp),
    Numeric(NumericOperator),
    Negate,
}

impl Kernel {
    pub(crate) fn prefix(symbol: &str) -> Option<Self> {
        if symbol == BinaryOp::Subtract.sql() {
            return Some(Self::Negate);
        }
        [
            NumericOperator::Plus,
            NumericOperator::SquareRoot,
            NumericOperator::CubeRoot,
            NumericOperator::Absolute,
            NumericOperator::BitNot,
        ]
        .into_iter()
        .find(|op| op.symbol() == symbol)
        .map(Self::Numeric)
    }

    fn from_operator(row: &BuiltinOperator) -> Option<Self> {
        match row.operator_kind() {
            OperatorKind::Prefix => Self::prefix(row.name),
            OperatorKind::Binary => match OperatorLowering::from_syntax(row.name)? {
                OperatorLowering::Binary(op) => Some(Self::Binary(op)),
                OperatorLowering::Dispatched(FunctionDispatch::NumericOperator(op)) => {
                    Some(Self::Numeric(op))
                }
                _ => None,
            },
            OperatorKind::Postfix => None,
        }
    }
}

pub(crate) struct Procedure {
    pub(crate) operator: &'static BuiltinOperator,
    pub(crate) kernel: Kernel,
}

// Several operator signatures may name a single procedure. All such rows must select the same implementation.
static PROCEDURES: LazyLock<BTreeMap<NonZeroU32, Procedure>> = LazyLock::new(|| {
    let mut entries = BTreeMap::new();
    for row in OPERATORS {
        if let Some(kernel) = Kernel::from_operator(row) {
            let oid = NonZeroU32::new(row.function).expect("operator procedure OID");
            let old = entries.insert(
                oid,
                Procedure {
                    operator: row,
                    kernel,
                },
            );
            debug_assert!(old.is_none_or(|other| other.kernel == kernel));
        }
    }
    entries
});

pub(crate) fn procedure(oid: NonZeroU32) -> Option<&'static Procedure> {
    PROCEDURES.get(&oid)
}

pub(crate) fn procedure_oid(oid: i64) -> Option<NonZeroU32> {
    let oid = NonZeroU32::new(u32::try_from(oid).ok()?)?;
    procedure(oid).map(|_| oid)
}
