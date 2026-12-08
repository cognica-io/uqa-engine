//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! System relation ACL defaults, persistence validation and effective privilege rules.

use super::{
    table::{role_has_privilege, TableACLPrivilege, TablePrivilegeCheck},
    table_binding::BoundTableACLEntry,
    BoundTableSecurity, TableSecurity,
};
use crate::catalog::resolution::RelationKind;
use crate::catalog::roles::identity::RoleSubject;
use crate::catalog::roles::{RoleDefinitions, RoleMembershipCatalog};
use crate::{ast::RoleAttribute, catalog::SystemRelation};
use std::ops::Deref;
use uqa_core::{memory::OwnedMap, RelationIdentity};

mod registry;
pub mod stored;
mod validation;
pub use registry::{CapturedSystemRelationSecurities, SystemRelationSecurities};
pub use validation::validate_security;

/// One catalog tuple ACL and its replacement identity. Equal ACL values can still be different committed tuples.
#[derive(Clone, Debug, PartialEq, Eq, serde::Serialize, serde::Deserialize)]
#[serde(rename = "SystemAcl")]
pub struct SystemACL<A = Vec<super::table_binding::BoundTableACLEntry>> {
    pub revision: [u8; 16],
    pub acl: A,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub location: Option<uqa_core::TupleLocation>,
}
#[derive(Clone, Debug, Default, PartialEq, Eq)]
pub struct SystemRelationSecurity {
    pub table: Option<SystemACL>,
    pub columns: OwnedMap<String, SystemACL>,
}
impl SystemRelation {
    pub(in crate::catalog) fn security_with_overrides(
        self,
        stored: Option<&SystemRelationSecurity>,
    ) -> BoundTableSecurity {
        let mut result = BoundTableSecurity::owner(crate::catalog::roles::RoleIdentity::BOOTSTRAP);
        let (bootstrap, count) = self.bootstrap_acl();
        let acl = stored
            .and_then(|security| security.table.as_ref())
            .map_or(&bootstrap[..count], |table| table.acl.as_slice());
        result.acl = Some(acl.to_vec());
        result.column_acls = self
            .effective_column_acls(stored)
            .map(|(name, acl)| (name.to_owned(), acl.to_vec()))
            .collect();
        result
    }

    pub(super) fn effective_column_acl<'a>(
        self,
        stored: Option<&'a SystemRelationSecurity>,
        column: &str,
    ) -> Option<&'a [BoundTableACLEntry]> {
        if let Some(entry) = stored.and_then(|security| security.columns.get(column)) {
            return Some(&entry.acl);
        }
        self.bootstrap_column_acls()
            .find_map(|(name, acl)| (name == column).then_some(acl))
    }

    pub(super) fn effective_column_acls(
        self,
        stored: Option<&SystemRelationSecurity>,
    ) -> impl Iterator<Item = (&str, &[BoundTableACLEntry])> + '_ {
        let overrides = stored
            .into_iter()
            .flat_map(|security| security.columns.iter())
            .filter(|(_, entry)| !entry.acl.is_empty())
            .map(|(name, entry)| (name.as_str(), entry.acl.as_slice()));
        let defaults = self.bootstrap_column_acls().filter(move |(name, _)| {
            stored.is_none_or(|security| !security.columns.contains_key(*name))
        });
        overrides.chain(defaults)
    }
}

impl SystemRelationSecurity {
    pub fn security(&self, relation: SystemRelation) -> BoundTableSecurity {
        relation.security_with_overrides(Some(self))
    }
    pub fn entry(&self, column: Option<&str>) -> Option<&SystemACL> {
        column.map_or_else(|| self.table.as_ref(), |column| self.columns.get(column))
    }
}
pub type SystemRelationSecurityRead<'a> = Box<dyn Deref<Target = SystemRelationSecurities> + 'a>;

pub trait SystemRelationSecurityCatalog {
    fn system_relation_securities(&self) -> SystemRelationSecurityRead<'_>;
    fn system_relation_security(&self, relation: SystemRelation) -> BoundTableSecurity {
        security(&self.system_relation_securities(), relation)
    }
}

pub fn security(
    securities: &SystemRelationSecurities,
    relation: SystemRelation,
) -> BoundTableSecurity {
    securities
        .get(&RelationIdentity::new(
            relation.namespace(),
            relation.name(),
        ))
        .map(|entry| entry.security(relation))
        .unwrap_or_else(|| relation.bootstrap_security())
}

pub const METADATA_PREFIX: &str = "uqa.system_relation_security.v1:";

pub fn metadata_key(relation: SystemRelation, column: Option<&str>) -> String {
    // Built-in attribute names are immutable; length and quoting never depend on a search path.
    format!(
        "{METADATA_PREFIX}{}:{}",
        relation.qualified_name(),
        column.unwrap_or("")
    )
}

fn masks_table_write(
    relation: SystemRelation,
    subject: &(impl RoleSubject + ?Sized),
    check: TablePrivilegeCheck,
    roles: &RoleDefinitions,
) -> bool {
    relation.namespace() == "pg_catalog"
        && relation.relation_kind() == RelationKind::Table
        && !check.grant_option
        && matches!(
            check.privilege,
            TableACLPrivilege::Insert
                | TableACLPrivilege::Update
                | TableACLPrivilege::Delete
                | TableACLPrivilege::Truncate
        )
        && !subject
            .role_definition(roles)
            .is_some_and(|role| role.has(RoleAttribute::Superuser))
}

pub fn has_table_privilege(
    relation: SystemRelation,
    security: &TableSecurity,
    subject: &(impl RoleSubject + ?Sized),
    check: TablePrivilegeCheck,
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
) -> bool {
    !masks_table_write(relation, subject, check, roles)
        && role_has_privilege(security, subject, check, roles, memberships)
}

pub fn has_column_privilege(
    relation: SystemRelation,
    security: &TableSecurity,
    column: &str,
    subject: &(impl RoleSubject + ?Sized),
    check: TablePrivilegeCheck,
    roles: &RoleDefinitions,
    memberships: &dyn RoleMembershipCatalog,
) -> bool {
    if !masks_table_write(relation, subject, check, roles) {
        return super::columns::role_has_column_privilege(
            security,
            column,
            subject,
            check,
            roles,
            memberships,
        );
    }
    // The system-table write mask applies to relation ACLs. Explicit attribute grants remain visible to column privilege inquiry.
    security.column_acls.get(column).is_some_and(|acl| {
        acl.iter().any(|entry| {
            entry.privileges.intersects(check.privilege.mask())
                && (entry.role.is_public()
                    || crate::catalog::roles::role_inherits(
                        roles,
                        memberships,
                        subject,
                        &entry.role,
                    ))
        })
    })
}

#[cfg(test)]
mod tests;
