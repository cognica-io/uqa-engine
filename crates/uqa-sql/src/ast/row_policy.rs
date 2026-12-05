//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{Expr, RoleRecipient};
use serde::{Deserialize, Serialize};

/// Policy roles and predicates as written. ALTER leaves an omitted clause in force.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowPolicyClauses {
    pub roles: Vec<RoleRecipient>,
    pub using: Option<Box<Expr>>,
    pub with_check: Option<Box<Expr>>,
}
