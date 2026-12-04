//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{LargeObjectMetadata, LargeObjectPrivileges};
use crate::{
    ast::RoleAttribute,
    catalog::{
        roles::{
            identity::RoleSubject, memberships::role_inherits_with_control, RoleDefinitions,
            RoleMemberships,
        },
        security::object_acl::ObjectAclDefault,
    },
    SQLError,
};
use uqa_core::memory::ProductionControl;

#[derive(Clone, Copy)]
pub enum LargeObjectPrivilege {
    Select,
    Update,
}

impl LargeObjectPrivilege {
    pub(super) fn set(self, rights: &mut LargeObjectPrivileges, value: bool) {
        match self {
            Self::Select => rights.select = value,
            Self::Update => rights.update = value,
        }
    }

    pub const fn granted_by(self, rights: LargeObjectPrivileges) -> bool {
        match self {
            Self::Select => rights.select,
            Self::Update => rights.update,
        }
    }
}

impl LargeObjectMetadata {
    pub fn allows(
        &self,
        roles: &RoleDefinitions,
        memberships: &RoleMemberships,
        subject: &(impl RoleSubject + ?Sized),
        privilege: LargeObjectPrivilege,
        grant_option: bool,
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        control.check()?;
        let superuser = subject
            .role_definition_with_control(roles, control)?
            .is_some_and(|role| role.has(RoleAttribute::Superuser));
        let grantees = self.acl.as_deref().map(|entries| {
            entries
                .iter()
                .filter(|entry| {
                    privilege.granted_by(if grant_option {
                        entry.grant_options
                    } else {
                        entry.privileges
                    })
                })
                .map(|entry| entry.role.as_ref())
        });
        ObjectAclDefault::OwnerOnly.try_allowed_grantees(
            &self.owner,
            grantees,
            grant_option,
            superuser,
            |role| role_inherits_with_control(roles, memberships, subject, role, control),
        )
    }
}
