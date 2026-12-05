//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish each object's ACL against the same retained role and object identities.

use super::LargeObjectContext;
use crate::{
    catalog::{
        large_objects::persist,
        notices::CatalogNotices,
        security::roles::dependencies::{
            prepare_role_dependencies_with_notices, RoleDependencyCandidate,
        },
    },
    row_locks::{
        binding::{acquire_relation, RelationLockSession},
        RelationLockMode,
    },
};
use std::collections::BTreeSet;
use uqa_core::catalog_role::RoleIdentity;
use uqa_sql::{
    ast::GrantTableStmt,
    catalog::{
        roles::identity::RoleSubject,
        security::{
            acl_command::{validate_requested_grantor, ACLCommandRoles},
            large_objects::{LargeObjectMetadata, LargeObjectPrivileges},
            object_acl::{bind_grantees, UsageGrantRoles},
        },
    },
    SQLError,
};

impl LargeObjectContext<'_> {
    pub(crate) fn remove_role_grants(
        &self,
        oid: u32,
        roles: &BTreeSet<RoleIdentity>,
    ) -> Result<(), SQLError> {
        self.change_authority(oid, |object| object.remove_role_grants(roles))
    }

    pub(crate) fn reassign_owner(&self, oid: u32, owner: RoleIdentity) -> Result<(), SQLError> {
        self.change_authority(oid, |object| {
            uqa_sql::catalog::security::object_acl::rewrite_bound_acl_owner(
                &mut object.acl,
                object.owner,
                owner,
                |kept, additional| {
                    kept.select |= additional.select;
                    kept.update |= additional.update;
                },
            );
            object.owner = owner;
            Ok(())
        })
    }

    fn change_authority(
        &self,
        oid: u32,
        change: impl FnOnce(&mut LargeObjectMetadata) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        self.lock_object(oid)?;
        self.writer.prepare_writer()?;
        let mut objects = self.state.objects_write();
        let current = objects.require_object(oid)?;
        let mut next = current.clone();
        change(&mut next)?;
        if next != *current {
            if let Some(catalog) = self.catalog {
                persist(catalog, oid, Some(&next))?;
            }
            objects.insert(oid, next)?;
            drop(objects);
            self.changes.catalog_registry_changed();
        }
        Ok(())
    }

    pub fn grant(
        &self,
        statement: &GrantTableStmt,
        oid_literals: &[String],
        relations: &dyn RelationLockSession,
        notices: &dyn CatalogNotices,
    ) -> Result<(), SQLError> {
        if let Some(grantor) = &statement.grantor {
            let roles = self.roles.roles.role_definitions();
            validate_requested_grantor(self.names, &roles, grantor)?;
        }
        let mut oids = Vec::with_capacity(oid_literals.len());
        for literal in oid_literals {
            let oid = uqa_sql::catalog::security::large_objects::object_oid(literal)?;
            self.lock_object(oid)?;
            self.state.objects().require_object(oid)?;
            oids.push(oid);
        }
        acquire_relation(
            relations,
            "pg_catalog.pg_largeobject_metadata",
            RelationLockMode::RowExclusive,
            false,
        )?
        .retain();
        let mut command_roles = ACLCommandRoles::default();
        let candidate = prepare_role_dependencies_with_notices(
            &self.roles,
            || self.writer.prepare_writer(),
            |warnings| {
                let roles = self.roles.roles.role_definitions();
                let resolved = command_roles.resolve(
                    self.names,
                    &roles,
                    &statement.grantees,
                    statement.grantor.as_ref(),
                )?;
                let grantees = bind_grantees(&resolved.grantees, &roles)?;
                let requested = LargeObjectPrivileges::requested(statement)?;
                let memberships = self.roles.roles.role_memberships();
                let guard = self.state.objects_write();
                let mut next = guard.clone();
                let mut dependencies = BTreeSet::new();
                for &oid in &oids {
                    let original = next.require_object(oid)?;
                    let mut object = original.clone();
                    object.change_acl(
                        oid,
                        statement,
                        requested,
                        &UsageGrantRoles {
                            grantees: &grantees,
                            current: &resolved.current_user,
                            roles: &roles,
                            memberships: &memberships,
                        },
                        warnings,
                    )?;
                    let before = referenced_roles(original);
                    for role in referenced_roles(&object).difference(&before) {
                        let name = role.role_name(&roles).ok_or_else(|| {
                            SQLError::Internal("large object ACL references a missing role".into())
                        })?;
                        dependencies.insert(name.to_owned());
                    }
                    next.insert(oid, object)?;
                }
                Ok(RoleDependencyCandidate {
                    value: (guard, next),
                    memberships,
                    roles,
                    dependencies,
                })
            },
            |warning| notices.notice(warning),
        )?;
        let (mut guard, next) = candidate.value;
        if let Some(catalog) = self.catalog {
            for &oid in &oids {
                persist(catalog, oid, Some(next.require_object(oid)?))?;
            }
        }
        **guard = next;
        drop(guard);
        drop(candidate.memberships);
        drop(candidate.roles);
        self.changes.catalog_registry_changed();
        Ok(())
    }
}

fn referenced_roles(object: &LargeObjectMetadata) -> BTreeSet<RoleIdentity> {
    crate::catalog::security::referenced_acl_roles(object.owner, object.acl.as_deref())
}
