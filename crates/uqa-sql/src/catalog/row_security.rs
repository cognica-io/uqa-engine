//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Row policies belong to the table whose rows they authorize. Role references retain their original catalog incarnations.

use crate::ast::{Expr, RoleRecipient, RowCommand, RowPolicyClauses};
use crate::catalog::roles::{resolve_role_specification, RoleDefinitions, RoleReferenceNames};
use crate::{SQLError, SQLNotice};
use serde::{Deserialize, Serialize};
use uqa_core::catalog_role::RoleIdentity;

mod predicate;
pub use predicate::{PolicyRange, PolicyRowBinding, StoredPolicyPredicate};

#[derive(Clone, Debug, Default, Serialize, Deserialize)]
pub struct TableRowSecurity {
    pub enabled: bool,
    pub forced: bool,
    pub policies: Vec<StoredRowPolicy>,
}

impl TableRowSecurity {
    pub fn is_default(&self) -> bool {
        !self.enabled && !self.forced && self.policies.is_empty()
    }
}

#[derive(Clone, Debug, Serialize, Deserialize)]
pub struct StoredRowPolicy {
    pub oid: u32,
    pub name: String,
    pub command: Option<RowCommand>,
    pub permissive: bool,
    pub roles: PolicyRoles,
    pub using: Option<Box<StoredPolicyPredicate>>,
    pub with_check: Option<Box<StoredPolicyPredicate>>,
}

#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub enum PolicyRoles {
    Public,
    Roles(Vec<RoleIdentity>),
}

impl PolicyRoles {
    /// Resolve in SQL order. PUBLIC covers every role and ends role lookup at its position.
    pub fn bind(
        recipients: &[RoleRecipient],
        names: &dyn RoleReferenceNames,
        roles: &RoleDefinitions,
        mut notice: impl FnMut(SQLNotice),
    ) -> Result<Self, SQLError> {
        if recipients.is_empty() {
            return Ok(Self::Public);
        }
        let mut bound = Vec::new();
        for role in recipients {
            match role {
                RoleRecipient::Public => {
                    if recipients.len() > 1 {
                        notice(
                            SQLNotice::warning("ignoring specified roles other than PUBLIC")
                                .with_sqlstate("22023")
                                .with_hint("All roles are members of the PUBLIC role."),
                        );
                    }
                    return Ok(Self::Public);
                }
                RoleRecipient::Role(role) => {
                    bound.push(
                        resolve_role_specification(names, role)
                            .bind(roles)?
                            .identity(),
                    );
                }
            }
        }
        Ok(Self::Roles(bound))
    }

    pub fn includes(&self, mut inherits: impl FnMut(&RoleIdentity) -> bool) -> bool {
        self.try_includes(|role| Ok::<_, std::convert::Infallible>(inherits(role)))
            .expect("infallible role membership lookup")
    }

    fn try_includes<E>(
        &self,
        mut inherits: impl FnMut(&RoleIdentity) -> Result<bool, E>,
    ) -> Result<bool, E> {
        let Self::Roles(roles) = self else {
            return Ok(true);
        };
        for role in roles {
            if inherits(role)? {
                return Ok(true);
            }
        }
        Ok(false)
    }
}

impl StoredRowPolicy {
    /// WITH CHECK defaults to USING. A missing predicate contributes no qualifier.
    pub fn check_expression(&self) -> Option<&Expr> {
        self.check_predicate()
            .map(|predicate| &predicate.expression)
    }

    pub fn check_predicate(&self) -> Option<&StoredPolicyPredicate> {
        self.with_check.as_deref().or(self.using.as_deref())
    }

    pub fn applies(
        &self,
        command: RowCommand,
        inherits: impl FnMut(&RoleIdentity) -> bool,
    ) -> bool {
        self.command.is_none_or(|scope| scope == command) && self.roles.includes(inherits)
    }
}

/// CREATE validates command-specific clauses before looking up roles and the table. ALTER validates against the stored command after binding its new expressions.
#[derive(Clone, Copy)]
pub enum PolicyDefinitionChange {
    Create,
    Alter,
}

impl PolicyDefinitionChange {
    pub fn validate<P>(
        self,
        command: Option<RowCommand>,
        clauses: &RowPolicyClauses<P>,
    ) -> Result<(), SQLError> {
        let message = match command {
            Some(RowCommand::Insert) if clauses.using.is_some() => {
                "only WITH CHECK expression allowed for INSERT"
            }
            Some(RowCommand::Select | RowCommand::Delete) if clauses.with_check.is_some() => {
                match self {
                    Self::Create => "WITH CHECK cannot be applied to SELECT or DELETE",
                    Self::Alter => "only USING expression allowed for SELECT, DELETE",
                }
            }
            _ => return Ok(()),
        };
        Err(SQLError::Routine {
            sqlstate: "42601".into(),
            message: message.into(),
        })
    }
}

mod access;
mod changes;
mod selection;
pub use access::{RowSecurityMode, RowSecurityStatus};
pub use changes::missing_drop_policy;
pub use selection::{PolicyCheckClause, PolicyPredicate, PolicyQualifier, PolicyQualifiers};

#[cfg(test)]
mod tests;
