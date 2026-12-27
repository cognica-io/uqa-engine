//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::ScalarExpr;
use crate::ast::{ComparisonOperator, FunctionBinding, FunctionDispatch, Quantifier};
use uqa_core::memory::{AllocationObserver, ObserveAllocations};
use uqa_core::Value;
use uqa_core::ValueRetentionError;

/// The array comparison selected for an ANY or ALL expression, including an IN list rewritten during binding.
pub struct ArrayComparison<'a> {
    pub quantifier: Quantifier,
    pub operator: ComparisonOperator,
    pub operand: &'a ScalarExpr,
    pub array: &'a ScalarExpr,
}

impl<'a> ArrayComparison<'a> {
    /// Only native strategies admit direct comparisons during pruning or compiled filtering. A declared operator must invoke its selected procedure.
    pub fn native(binding: &FunctionBinding, args: &'a [ScalarExpr]) -> Option<Self> {
        if binding.operator_oid().is_some() {
            return None;
        }
        if let Some(selected) = binding.array_operator() {
            let [operand, array, _] = args else {
                return None;
            };
            return Some(Self {
                quantifier: Self::quantifier(binding.dispatch?)?,
                operator: selected.comparison()?,
                operand,
                array,
            });
        }
        Self::from_call(binding.dispatch?, args)
    }

    fn quantifier(dispatch: FunctionDispatch) -> Option<Quantifier> {
        match dispatch {
            FunctionDispatch::AnyOperator => Some(Quantifier::Any),
            FunctionDispatch::AllOperator => Some(Quantifier::All),
            _ => None,
        }
    }

    /// The third argument carries the parser's comparison token for the selected operation.
    pub fn from_call(dispatch: FunctionDispatch, args: &'a [ScalarExpr]) -> Option<Self> {
        let quantifier = Self::quantifier(dispatch)?;
        let [operand, array, ScalarExpr::Literal(Value::Str(symbol))] = args else {
            return None;
        };
        Some(Self {
            quantifier,
            operator: ComparisonOperator::from_symbol(symbol)?,
            operand,
            array,
        })
    }
}

/// The selected implementation and catalog OID of every test against a subquery output column.
#[derive(Debug, Clone, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
pub enum BoundSubqueryTest {
    Comparison {
        strategy: ComparisonOperator,
        operators: Vec<u32>,
    },
    Function {
        operator: u32,
        binding: FunctionBinding,
    },
}

impl BoundSubqueryTest {
    /// Operator identities in the order of the subquery's output columns.
    pub fn operators(&self) -> &[u32] {
        match self {
            Self::Comparison { operators, .. } => operators,
            Self::Function { operator, .. } => std::slice::from_ref(operator),
        }
    }
}

impl ObserveAllocations for BoundSubqueryTest {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        match self {
            Self::Comparison { operators, .. } => observer.child(operators),
            Self::Function { binding, .. } => observer.child(binding),
        }
    }
}
