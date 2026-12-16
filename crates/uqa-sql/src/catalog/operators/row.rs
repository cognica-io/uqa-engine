//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! A catalog operator retains its namespace, owner and signature even while it is a shell.

use super::declared::StoredOperator;
use super::{BuiltinOperator, OperandType, OperatorKind};
use uqa_core::catalog_role::RoleIdentity;

#[derive(Clone, Copy)]
pub struct OperatorRow<'a> {
    pub oid: u32,
    pub name: &'a str,
    pub namespace: i64,
    pub owner: RoleIdentity,
    pub left: u32,
    pub right: u32,
    pub result: u32,
    pub commutator: u32,
    pub negator: u32,
    pub function: u32,
    pub restrict: u32,
    pub join: u32,
    pub can_merge: bool,
    pub can_hash: bool,
}

impl OperatorRow<'_> {
    pub const fn kind(self) -> &'static str {
        OperatorKind::from_operands(self.left, self.right).code()
    }

    pub fn builtin(op: &'static BuiltinOperator, namespace: i64) -> OperatorRow<'static> {
        OperatorRow {
            oid: op.oid,
            name: op.name,
            namespace,
            owner: RoleIdentity::BOOTSTRAP,
            left: op.left as u32,
            right: op.right as u32,
            result: op.result as u32,
            commutator: op.commutator,
            negator: op.negator,
            function: op.function,
            restrict: op.restrict,
            join: op.join,
            can_merge: op.can_merge,
            can_hash: op.can_hash,
        }
    }
}

impl<'a> From<&'a StoredOperator> for OperatorRow<'a> {
    fn from(op: &'a StoredOperator) -> Self {
        let implementation = op.implementation;
        Self {
            oid: op.oid.get(),
            name: op.symbol.as_str(),
            namespace: i64::from(op.namespace.get()),
            owner: op.owner,
            left: op
                .arguments
                .left
                .map_or(OperandType::Absent as u32, std::num::NonZeroU32::get),
            right: op.arguments.right.get(),
            result: implementation.map_or(0, |entry| entry.result.get()),
            commutator: op.links.commutator.map_or(0, std::num::NonZeroU32::get),
            negator: op.links.negator.map_or(0, std::num::NonZeroU32::get),
            function: implementation.map_or(0, |entry| entry.function.get()),
            restrict: implementation
                .and_then(|entry| entry.restriction)
                .map_or(0, std::num::NonZeroU32::get),
            join: implementation
                .and_then(|entry| entry.join)
                .map_or(0, std::num::NonZeroU32::get),
            can_merge: implementation.is_some_and(|entry| entry.merges),
            can_hash: implementation.is_some_and(|entry| entry.hashes),
        }
    }
}
