//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Expr, RoleRecipient};
use serde::{Deserialize, Serialize};

/// Policy roles and predicates as written. ALTER leaves an omitted clause in force.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowPolicyClauses<P = Expr> {
    pub roles: Vec<RoleRecipient>,
    pub using: Option<Box<P>>,
    pub with_check: Option<Box<P>>,
}

impl<P> RowPolicyClauses<P> {
    /// Transform the supplied predicates in SQL order, preserving omitted clauses and role specifications.
    pub fn try_map_predicates<T, E>(
        self,
        mut bind: impl FnMut(P) -> Result<T, E>,
    ) -> Result<RowPolicyClauses<T>, E> {
        let mut predicate = |clause: Option<Box<P>>| {
            clause
                .map(|expression| bind(*expression).map(Box::new))
                .transpose()
        };
        Ok(RowPolicyClauses {
            roles: self.roles,
            using: predicate(self.using)?,
            with_check: predicate(self.with_check)?,
        })
    }
}
