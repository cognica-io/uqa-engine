//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{CatalogObjectName, Expr, RoleRecipient, RowCommand};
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

#[derive(Debug, Clone, Serialize, Deserialize)]
pub struct RowPolicyStmt {
    pub table: CatalogObjectName,
    pub name: String,
    pub action: RowPolicyAction,
}

#[derive(Debug, Clone, Serialize, Deserialize)]
pub enum RowPolicyAction<P = Expr> {
    Create {
        /// `None` denotes the SQL command scope `ALL`.
        command: Option<RowCommand>,
        permissive: bool,
        clauses: RowPolicyClauses<P>,
    },
    Alter(RowPolicyClauses<P>),
    Rename(String),
    Drop {
        if_exists: bool,
        cascade: bool,
    },
}

impl<P> RowPolicyAction<P> {
    #[must_use]
    pub const fn command_tag(&self) -> &'static str {
        self.resolved_tag().name()
    }

    pub(crate) const fn resolved_tag(&self) -> super::CommandTag {
        match self {
            Self::Create { .. } => super::CommandTag::CreatePolicy,
            Self::Alter(_) | Self::Rename(_) => super::CommandTag::AlterPolicy,
            Self::Drop { .. } => super::CommandTag::DropPolicy,
        }
    }

    #[must_use]
    pub const fn clauses(&self) -> Option<&RowPolicyClauses<P>> {
        match self {
            Self::Create { clauses, .. } | Self::Alter(clauses) => Some(clauses),
            Self::Rename(_) | Self::Drop { .. } => None,
        }
    }

    pub fn clauses_mut(&mut self) -> Option<&mut RowPolicyClauses<P>> {
        match self {
            Self::Create { clauses, .. } | Self::Alter(clauses) => Some(clauses),
            Self::Rename(_) | Self::Drop { .. } => None,
        }
    }
}

impl<P> RowPolicyAction<P> {
    pub fn try_map_clauses<T, E>(
        self,
        bind: impl FnOnce(RowPolicyClauses<P>) -> Result<RowPolicyClauses<T>, E>,
    ) -> Result<RowPolicyAction<T>, E> {
        Ok(match self {
            Self::Create {
                command,
                permissive,
                clauses,
            } => RowPolicyAction::Create {
                command,
                permissive,
                clauses: bind(clauses)?,
            },
            Self::Alter(clauses) => RowPolicyAction::Alter(bind(clauses)?),
            Self::Rename(name) => RowPolicyAction::Rename(name),
            Self::Drop { if_exists, cascade } => RowPolicyAction::Drop { if_exists, cascade },
        })
    }
}
