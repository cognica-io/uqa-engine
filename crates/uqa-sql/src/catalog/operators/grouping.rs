//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Parenthesis rules for the operator tokens in `PostgreSQL` expressions.

use super::{BuiltinOperator, OperatorKind, OperatorRow};
use crate::ast::{BinaryOp, NumericOperator};

/// Only the five basic binary arithmetic operators can share an unparenthesized
/// operand with another operator in a pretty-printed expression.
#[derive(Clone, Copy, Debug, Eq, PartialEq)]
pub enum OperatorGrouping {
    Additive,
    Multiplicative,
    Other,
}

impl OperatorGrouping {
    /// Equal priority permits the left operand only, preserving associativity
    /// even for overloaded arithmetic and inexact values.
    #[must_use]
    pub fn permits(self, child: Self, right: bool) -> bool {
        match (self, child) {
            (Self::Additive, Self::Multiplicative) => true,
            (Self::Additive, Self::Additive) | (Self::Multiplicative, Self::Multiplicative) => {
                !right
            }
            _ => false,
        }
    }

    // Classify the declared grammar token in the operator catalog. Neither the
    // procedure implementing it nor its schema changes the token's grammar.
    fn declared(kind: OperatorKind, token: &str) -> Self {
        if kind != OperatorKind::Binary {
            return Self::Other;
        }
        [
            BinaryOp::Add,
            BinaryOp::Subtract,
            BinaryOp::Multiply,
            BinaryOp::Divide,
        ]
        .into_iter()
        .find(|op| op.sql() == token)
        .map(Self::from)
        .or_else(|| {
            (token == NumericOperator::Modulo.symbol()).then(|| Self::from(NumericOperator::Modulo))
        })
        .unwrap_or(Self::Other)
    }
}

impl From<BinaryOp> for OperatorGrouping {
    fn from(op: BinaryOp) -> Self {
        match op {
            BinaryOp::Add | BinaryOp::Subtract => Self::Additive,
            BinaryOp::Multiply | BinaryOp::Divide => Self::Multiplicative,
            _ => Self::Other,
        }
    }
}

impl From<NumericOperator> for OperatorGrouping {
    fn from(op: NumericOperator) -> Self {
        match op {
            NumericOperator::Modulo => Self::Multiplicative,
            _ => Self::Other,
        }
    }
}

impl BuiltinOperator {
    pub(crate) fn grouping(&self) -> OperatorGrouping {
        OperatorGrouping::declared(self.operator_kind(), self.name)
    }
}

impl OperatorRow<'_> {
    #[must_use]
    pub fn grouping(self) -> OperatorGrouping {
        OperatorGrouping::declared(
            OperatorKind::from_operands(self.left, self.right),
            self.name,
        )
    }
}
