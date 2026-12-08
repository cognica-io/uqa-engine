//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::TableRowSecurity;
use crate::{
    ast::RoleAttribute,
    catalog::roles::{
        identity::RoleSubject, memberships::role_inherits_with_control, RoleDefinitions,
        RoleIdentity, RoleMembershipCatalog,
    },
    SQLError,
};
use uqa_core::memory::ProductionControl;

/// A query may apply policies or require that its results are unfiltered.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowSecurityMode {
    ApplyPolicies,
    RequireUnfiltered,
}

impl RowSecurityMode {
    pub const fn from_enabled(enabled: bool) -> Self {
        if enabled {
            Self::ApplyPolicies
        } else {
            Self::RequireUnfiltered
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum RowSecurityStatus {
    Disabled,
    Bypassed,
    Enforced { owner: bool },
}

impl RowSecurityStatus {
    pub fn require_unfiltered(self, table: &str) -> Result<(), SQLError> {
        if let Self::Enforced { owner } = self {
            return Err(SQLError::Diagnostic {
                sqlstate: "42501".into(),
                message: format!("query would be affected by row-level security policy for table \"{table}\""),
                detail: None,
                hint: owner.then(|| "To disable the policy for the table's owner, use ALTER TABLE NO FORCE ROW LEVEL SECURITY.".into()),
            });
        }
        Ok(())
    }
}

impl TableRowSecurity {
    /// Role changes can change a bypassed policy decision. Referential actions run as the owner even on a forced table.
    pub fn status(
        &self,
        owner: RoleIdentity,
        subject: &(impl RoleSubject + ?Sized),
        roles: &RoleDefinitions,
        memberships: &dyn RoleMembershipCatalog,
        referential_action: bool,
        control: &ProductionControl<'_>,
    ) -> Result<RowSecurityStatus, SQLError> {
        control.check()?;
        if !self.enabled {
            return Ok(RowSecurityStatus::Disabled);
        }
        if subject
            .role_definition_with_control(roles, control)?
            .is_some_and(|role| {
                role.has(RoleAttribute::Superuser) || role.has(RoleAttribute::BypassRLS)
            })
        {
            return Ok(RowSecurityStatus::Bypassed);
        }
        let owner = role_inherits_with_control(roles, memberships, subject, &owner, control)?;
        if owner && (!self.forced || referential_action) {
            return Ok(RowSecurityStatus::Bypassed);
        }
        Ok(RowSecurityStatus::Enforced { owner })
    }
}
