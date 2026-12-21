//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select range predicates from the search strategy of the resolved range or multirange operator.

use crate::ast::{FunctionDispatch, RangeFunctionOperation};
use crate::catalog::{
    access_methods::GIST,
    index::operator_families::{FAMILY_OPERATORS, GIST_OVERLAP_STRATEGY},
    operators::{builtin_operator, OperandType},
};
use crate::{ColumnType, SQLError};
use std::collections::BTreeMap;
use std::sync::LazyLock;
use uqa_core::memory::ProductionControl;

// The same GiST strategy applies to range/range, range/multirange and multirange/multirange signatures. pg_amop also gives the indexed direction of element containment; pg_operator supplies its commutator.
static PREDICATES: LazyLock<BTreeMap<u32, RangeFunctionOperation>> = LazyLock::new(|| {
    use RangeFunctionOperation as Op;
    let mut predicates = BTreeMap::new();
    for member in FAMILY_OPERATORS
        .iter()
        .filter(|member| member.method == GIST.oid.0)
    {
        let operator = builtin_operator(member.operator).expect("bootstrap family operator");
        if !matches!(
            operator.left,
            OperandType::AnyRange | OperandType::AnyMultirange
        ) {
            continue;
        }
        let operation = match member.strategy {
            1 => Op::StrictlyLeft,
            2 => Op::DoesNotExtendRight,
            GIST_OVERLAP_STRATEGY => Op::Overlap,
            4 => Op::DoesNotExtendLeft,
            5 => Op::StrictlyRight,
            6 => Op::Adjacent,
            7 => Op::Contains,
            8 => Op::ContainedBy,
            16 => {
                predicates.insert(operator.commutator, Op::ElementContainedBy);
                Op::ContainsElement
            }
            _ => continue,
        };
        predicates.insert(operator.oid, operation);
    }
    predicates
});

impl super::BinaryOperatorCatalogEntry {
    pub(crate) fn predicate_dispatch(
        self,
        operands: [&ColumnType; 2],
        control: &ProductionControl<'_>,
    ) -> Result<Option<FunctionDispatch>, SQLError> {
        if let Some(dispatch) = u32::try_from(self.oid)
            .ok()
            .and_then(builtin_operator)
            .and_then(crate::catalog::operators::Kernel::predicate)
        {
            return Ok(Some(dispatch));
        }
        let Some(operation) = u32::try_from(self.oid)
            .ok()
            .and_then(|oid| PREDICATES.get(&oid))
        else {
            return Ok(None);
        };
        let range = if *operation == RangeFunctionOperation::ElementContainedBy {
            operands[1]
        } else {
            operands[0]
        };
        super::super::range::typed_dispatch(*operation, range, None, None, control)
    }
}

impl RangeFunctionOperation {
    pub(crate) fn for_procedure(oid: i64) -> Option<Self> {
        static PROCEDURES: LazyLock<BTreeMap<i64, RangeFunctionOperation>> = LazyLock::new(|| {
            PREDICATES
                .iter()
                .map(|(&id, &operation)| {
                    let row = builtin_operator(id).expect("range operator");
                    (i64::from(row.function), operation)
                })
                .collect()
        });
        PROCEDURES.get(&oid).copied()
    }

    pub(crate) fn catalog_token(token: &str) -> Option<&'static str> {
        super::binary_overloads(token)
            .find(|operator| {
                PREDICATES.contains_key(&operator.oid)
                    || crate::catalog::operators::NetworkPredicate::for_operator(operator).is_some()
            })
            .map(|operator| operator.name)
    }

    pub(crate) fn operator_symbol(self) -> Option<&'static str> {
        PREDICATES.iter().find_map(|(oid, &operation)| {
            (operation == self).then(|| builtin_operator(*oid).expect("range operator").name)
        })
    }
}

impl crate::ast::FunctionBinding {
    /// A named predicate has a procedure identity but no operator syntax site.
    /// Only the latter uses the operator's unknown-input matching rules.
    pub(crate) fn is_range_predicate_call(&self) -> bool {
        matches!(
            self.dispatch,
            Some(FunctionDispatch::Range { .. } | FunctionDispatch::DeclaredRange { .. })
        ) && self.builtin_oid.is_some()
            && self.operator_oid().is_none()
            && self.scalar_operator().is_none()
    }
}
