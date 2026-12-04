//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{CatalogObjectName, Expr, RoleRecipient, RowCommand};
use serde::{Deserialize, Serialize};

/// Policy roles and predicates as written. ALTER leaves an omitted clause in force.
#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowPolicyClauses {
    pub roles: Vec<RoleRecipient>,
    pub using: Option<Box<Expr>>,
    pub with_check: Option<Box<Expr>>,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowPolicyStmt {
    pub table: CatalogObjectName,
    pub name: String,
    pub action: RowPolicyAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RowPolicyAction {
    Create {
        /// `None` denotes the SQL command scope `ALL`.
        command: Option<RowCommand>,
        permissive: bool,
        clauses: RowPolicyClauses,
    },
    Alter(RowPolicyClauses),
    Rename(String),
    Drop {
        if_exists: bool,
        cascade: bool,
    },
}

impl RowPolicyAction {
    #[must_use]
    pub const fn command_tag(&self) -> &'static str {
        match self {
            Self::Create { .. } => "CREATE POLICY",
            Self::Alter(_) | Self::Rename(_) => "ALTER POLICY",
            Self::Drop { .. } => "DROP POLICY",
        }
    }

    #[must_use]
    pub const fn clauses(&self) -> Option<&RowPolicyClauses> {
        match self {
            Self::Create { clauses, .. } | Self::Alter(clauses) => Some(clauses),
            Self::Rename(_) | Self::Drop { .. } => None,
        }
    }

    pub(crate) fn clauses_mut(&mut self) -> Option<&mut RowPolicyClauses> {
        match self {
            Self::Create { clauses, .. } | Self::Alter(clauses) => Some(clauses),
            Self::Rename(_) | Self::Drop { .. } => None,
        }
    }
}
