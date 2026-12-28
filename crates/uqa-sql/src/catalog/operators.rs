//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bootstrap operator identities shared by SQL overload resolution and `pg_operator`.

pub mod declared;
mod procedures;
pub(crate) use procedures::{procedure, procedure_oid, Kernel, NetworkPredicate, Procedure};
mod row;
pub use row::OperatorRow;

pub use uqa_sql_types::catalog::operators::OperandType;

#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub struct BuiltinOperator {
    pub oid: u32,
    pub name: &'static str,
    pub left: OperandType,
    pub right: OperandType,
    pub result: OperandType,
    pub commutator: u32,
    pub negator: u32,
    pub function: u32,
    pub restrict: u32,
    pub join: u32,
    pub can_merge: bool,
    pub can_hash: bool,
}

#[derive(Clone, Copy, Eq, Ord, PartialEq, PartialOrd)]
pub(crate) enum OperatorKind {
    Binary,
    Prefix,
    Postfix,
}

impl BuiltinOperator {
    pub(crate) fn procedure(&self) -> &'static super::builtin_routines::BuiltinRoutineCatalogEntry {
        super::builtin_routines::bootstrap_routine_by_oid(i64::from(self.function))
            .expect("bootstrap operator procedure")
    }

    pub(crate) const fn operator_kind(&self) -> OperatorKind {
        OperatorKind::from_operands(self.left as u32, self.right as u32)
    }
    pub const fn kind(&self) -> &'static str {
        self.operator_kind().code()
    }
}

impl OperatorKind {
    const fn from_operands(left: u32, right: u32) -> Self {
        if left == OperandType::Absent as u32 {
            Self::Prefix
        } else if right == OperandType::Absent as u32 {
            Self::Postfix
        } else {
            Self::Binary
        }
    }

    const fn code(self) -> &'static str {
        match self {
            Self::Binary => "b",
            Self::Prefix => "l",
            Self::Postfix => "r",
        }
    }
}

mod grouping;
pub use grouping::OperatorGrouping;
mod scalar;
pub use scalar::ScalarOperator;
mod collection;
pub(crate) use collection::CollectionOperator;
mod data;
pub use data::OPERATORS;

/// Look up an exact bootstrap OID in catalog order, including unary operators.
pub const fn builtin_operator(oid: u32) -> Option<&'static BuiltinOperator> {
    let mut low = 0;
    let mut high = OPERATORS.len();
    while low < high {
        let middle = low + (high - low) / 2;
        let entry = &OPERATORS[middle];
        if entry.oid < oid {
            low = middle + 1;
        } else if entry.oid > oid {
            high = middle;
        } else {
            return Some(entry);
        }
    }
    None
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::index::operator_families::{
        FAMILY_OPERATORS, OPERATOR_FAMILIES, SUPPORT_PROCEDURES,
    };
    use std::collections::BTreeMap;

    #[test]
    fn operator_catalog_references_resolve_in_both_directions() {
        for op in OPERATORS {
            assert_eq!(builtin_operator(op.oid), Some(op));
            let procedure = op.procedure();
            let inputs = [op.left, op.right]
                .into_iter()
                .filter(|ty| *ty != OperandType::Absent)
                .map(|ty| ty as i64);
            assert!(
                inputs.eq(procedure.argument_types.iter().copied()),
                "operator {}",
                op.oid
            );
            assert_eq!(
                procedure.return_type, op.result as i64,
                "operator {}",
                op.oid
            );
            if op.commutator != 0 {
                assert_eq!(builtin_operator(op.commutator).unwrap().commutator, op.oid);
            }
            if op.negator != 0 {
                assert_eq!(builtin_operator(op.negator).unwrap().negator, op.oid);
            }
        }
        let families: BTreeMap<_, _> = OPERATOR_FAMILIES
            .iter()
            .map(|family| (family.oid, family.method))
            .collect();
        for member in FAMILY_OPERATORS {
            let operator = builtin_operator(member.operator).unwrap();
            assert_eq!(
                (operator.left as u32, operator.right as u32),
                (member.left_type, member.right_type)
            );
            assert_eq!(families.get(&member.family), Some(&member.method));
            if member.sort_family != 0 {
                assert_eq!(
                    families.get(&member.sort_family),
                    Some(&crate::catalog::access_methods::BTREE.oid.0)
                );
            }
        }
        assert!(SUPPORT_PROCEDURES
            .iter()
            .all(|proc| families.contains_key(&proc.family)));
        assert_eq!(builtin_operator(0), None);
        assert_eq!(builtin_operator(u32::MAX), None);
    }
}
