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
    Network(NetworkPredicate),
    TextSearch,
    Negate,
}

/// Network search strategies from `PostgreSQL`'s `stratnum.h`. The operator
/// family identifies the operation even when the token also denotes a shift.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum NetworkPredicate {
    Subnet,
    SubnetOrEqual,
    Supernet,
    SupernetOrEqual,
    Overlap,
}

impl NetworkPredicate {
    pub(crate) fn for_operator(row: &BuiltinOperator) -> Option<Self> {
        use crate::catalog::{
            access_methods::GIST,
            index::operator_families::{FAMILY_OPERATORS, GIST_OVERLAP_STRATEGY},
        };
        if row.left != OperandType::Inet || row.right != OperandType::Inet {
            return None;
        }
        let entry = FAMILY_OPERATORS
            .iter()
            .find(|member| member.method == GIST.oid.0 && member.operator == row.oid)?;
        Some(match entry.strategy {
            GIST_OVERLAP_STRATEGY => Self::Overlap,
            24 => Self::Subnet,
            25 => Self::SubnetOrEqual,
            26 => Self::Supernet,
            27 => Self::SupernetOrEqual,
            _ => return None,
        })
    }
}

impl Kernel {
    /// Select the procedure attached to the resolved Boolean signature.
    /// Overloaded syntax alone cannot distinguish JSON path from text search.
    pub(crate) fn predicate(row: &BuiltinOperator) -> Option<FunctionDispatch> {
        let oid = NonZeroU32::new(row.function)?;
        let Procedure::Operator {
            kernel: Self::JSONPath(_) | Self::JSONExists(_) | Self::Network(_) | Self::TextSearch,
            ..
        } = procedure(oid)?
        else {
            return None;
        };
        Some(FunctionDispatch::OperatorProcedure(oid))
    }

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

    /// Predicates identified by the bootstrap signature before lowering a
    /// token. This also covers aliases sharing the same procedure.
    pub(crate) fn signature_predicate(row: &BuiltinOperator) -> Option<Self> {
        use OperandType::{TSQuery, TSVector};
        if matches!(
            (row.left, row.right),
            (TSVector, TSQuery) | (TSQuery, TSVector)
        ) {
            return Some(Self::TextSearch);
        }
        NetworkPredicate::for_operator(row).map(Self::Network)
    }

    fn from_operator(row: &BuiltinOperator) -> Option<Self> {
        if let Some(kernel) = Self::signature_predicate(row) {
            return Some(kernel);
        }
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
    /// Range arithmetic is closed over one concrete range or multirange family.
    pub(crate) fn returns_operand_type(&self) -> bool {
        matches!(self, Self::Operator { operator, .. } if matches!(operator.result, OperandType::AnyRange | OperandType::AnyMultirange))
    }

    pub(crate) fn result_type(
        &self,
        binding: &crate::ast::FunctionBinding,
        catalog: Option<&dyn crate::expr::SQLValueCatalog>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_core::memory::Produced<crate::ColumnType>>, crate::SQLError> {
        if self.returns_operand_type() {
            let operand = binding
                .output_types()
                .into_iter()
                .flatten()
                .copied()
                .find(|&oid| oid != crate::ast::ExpressionPseudoType::Unknown as u32)
                .ok_or_else(crate::type_resolution::polymorphic_unknown)?;
            let ty = crate::expr::type_by_oid_with_control(operand, catalog, control)?;
            return Ok(Some(
                crate::type_resolution::base_type(&ty).clone_with_control(control)?,
            ));
        }
        crate::catalog::type_metadata::builtin_routine_type_with_control(
            u32::try_from(self.entry().return_type).expect("bootstrap type OID"),
            control,
        )
    }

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
