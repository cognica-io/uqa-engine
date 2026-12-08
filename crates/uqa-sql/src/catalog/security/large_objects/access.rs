//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{LargeObjectMetadata, LargeObjectPrivileges};
use crate::{
    catalog::{
        roles::{identity::RoleSubject, RoleDefinitions, RoleMembershipCatalog},
        security::{object_grants::ObjectGrants, rights::Privilege},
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
    fn privilege(self) -> Privilege {
        match self {
            Self::Select => Privilege::Select,
            Self::Update => Privilege::Update,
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
    pub(super) fn grants(&self) -> ObjectGrants<'_, LargeObjectPrivileges> {
        ObjectGrants {
            owner: self.owner,
            acl: self.acl.as_deref(),
            rights: crate::ast::DefaultACLObject::LargeObject.rights(),
        }
    }

    pub fn allows(
        &self,
        roles: &RoleDefinitions,
        memberships: &dyn RoleMembershipCatalog,
        subject: &(impl RoleSubject + ?Sized),
        privilege: LargeObjectPrivilege,
        grant_option: bool,
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        self.grants().allows(
            roles,
            memberships,
            subject,
            privilege.privilege(),
            grant_option,
            control,
        )
    }
}
