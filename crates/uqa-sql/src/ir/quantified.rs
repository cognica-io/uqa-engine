//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::ast::{ComparisonOperator, FunctionBinding};
use uqa_core::memory::{AllocationObserver, ObserveAllocations};
use uqa_core::ValueRetentionError;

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
