//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bootstrap operator procedures share the kernels chosen by operator syntax.

use super::{BuiltinOperator, OperandType, OperatorKind, ScalarOperator, OPERATORS};
use crate::catalog::{
    access_methods::BTREE,
    builtin_routines::{
        bootstrap_routine_by_oid, BuiltinRoutineCatalogEntry, JSONFunction, JSONOperation,
        JSONPathOperation,
    },
    index::operator_families::{slots, OPERATOR_FAMILIES, SUPPORT_PROCEDURES},
};
use crate::{
    ast::{BinaryOp, FunctionDispatch, NumericOperator},
    compiler::OperatorLowering,
};
use std::{collections::BTreeMap, num::NonZeroU32, sync::LazyLock};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum Kernel {
    Binary(BinaryOp),
    Numeric(NumericOperator),
    JSONExists(ScalarOperator),
    JSONPath(JSONPathOperation),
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
        // An anyenum procedure also implements an operator, but its function
        // call must infer the concrete enum before coercing unknown inputs.
        if crate::ast::EnumFunctionOperation::by_oid(i64::from(row.function)).is_some() {
            return None;
        }
        if let Some(JSONFunction {
            operation: JSONOperation::Path(op),
            operator: true,
            ..
        }) = JSONFunction::by_oid(i64::from(row.function))
        {
            return Some(Self::JSONPath(op));
        }
        match row.operator_kind() {
            OperatorKind::Prefix => Self::prefix(row.name),
            OperatorKind::Binary => match OperatorLowering::from_syntax(row.name)? {
                OperatorLowering::Binary(op) => Some(Self::Binary(op)),
                OperatorLowering::Call(op) if op.uses_json_existence_kernel() => {
                    Some(Self::JSONExists(op))
                }
                OperatorLowering::Dispatched(FunctionDispatch::NumericOperator(op)) => {
                    Some(Self::Numeric(op))
                }
                _ => None,
            },
            OperatorKind::Postfix => None,
        }
    }
}

pub(crate) enum Procedure {
    Operator {
        operator: &'static BuiltinOperator,
        kernel: Kernel,
    },
    IntegerComparison {
        entry: &'static BuiltinRoutineCatalogEntry,
        difference: bool,
    },
}

impl Procedure {
    pub(crate) fn entry(&self) -> &'static BuiltinRoutineCatalogEntry {
        match self {
            Self::Operator { operator, .. } => operator.procedure(),
            Self::IntegerComparison { entry, .. } => entry,
        }
    }
}

fn integer(oid: u32) -> Option<OperandType> {
    match OperandType::from_oid(oid)? {
        ty @ (OperandType::Int2 | OperandType::Int4 | OperandType::Int8) => Some(ty),
        _ => None,
    }
}

// Several operator signatures may name a single procedure. All such rows must select the same implementation.
static PROCEDURES: LazyLock<BTreeMap<NonZeroU32, Procedure>> = LazyLock::new(|| {
    let mut entries = BTreeMap::new();
    for row in OPERATORS {
        if let Some(kernel) = Kernel::from_operator(row) {
            let oid = NonZeroU32::new(row.function).expect("operator procedure OID");
            let old = entries.insert(
                oid,
                Procedure::Operator {
                    operator: row,
                    kernel,
                },
            );
            debug_assert!(old.is_none_or(|other| matches!(other, Procedure::Operator{kernel:previous,..} if previous == kernel)));
        }
    }
    for proc in SUPPORT_PROCEDURES {
        if proc.number != slots::COMPARISON
            || !OPERATOR_FAMILIES
                .iter()
                .any(|family| family.oid == proc.family && family.method == BTREE.oid.0)
        {
            continue;
        }
        let (Some(left), Some(right)) = (integer(proc.left_type), integer(proc.right_type)) else {
            continue;
        };
        let entry = bootstrap_routine_by_oid(i64::from(proc.function))
            .expect("B-tree comparison procedure");
        let oid = NonZeroU32::new(proc.function).expect("B-tree procedure OID");
        // PostgreSQL can subtract two int2 inputs in the int4 result without overflow.
        let difference = left == OperandType::Int2 && left == right;
        let old = entries.insert(oid, Procedure::IntegerComparison { entry, difference });
        debug_assert!(old.is_none());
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
