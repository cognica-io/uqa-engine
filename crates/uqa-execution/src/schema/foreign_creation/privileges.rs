//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind foreign ACL targets and recipients in the owning metadata transaction.

use super::ForeignCreationContext;
use crate::{
    catalog::security::roles::{
        dependencies::{prepare_role_dependencies_with_notices, RoleDependencyCandidate},
        locking::RoleLockContext,
    },
    row_locks::{shared_objects::SharedCatalogLock, RelationLockMode},
    schema::foreign_objects::ForeignTarget,
};
use std::collections::BTreeSet;
use uqa_sql::{
    ast::{ForeignUsageTarget, GrantForeignUsageStmt},
    catalog::{
        roles::resolve_role_specification,
        security::{
            acl_command::{validate_grantor, ACLCommandRoles},
            object_acl::{self, ObjectACLDefault, UsageGrantRoles, UsagePrivilegeObject},
        },
    },
    SQLError, SQLNotice,
};

impl ForeignCreationContext<'_> {
    pub fn grant_foreign_usage(
        &self,
        statement: &GrantForeignUsageStmt,
        grants: &mut crate::catalog::extensions::privileges::GrantTargets,
    ) -> Result<(), SQLError> {
        self.namespace
            .synchronize_catalog_registries()
            .map_err(|error| uqa_sql::catalog::errors::storage_error("foreign catalog", &error))?;
        if let Some(grantor) = &statement.grantor {
            let roles = self.creation.roles.role_definitions();
            let name =
                resolve_role_specification(self.creation.names, grantor).catalog_name(&roles)?;
            validate_grantor(Some(&name), &self.creation.names.current_role(), &roles)?;
        }
        for name in &statement.names {
            let initial = self.foreign_grant_target(statement.kind, name)?;
            let address = initial.address();
            grants.object(address);
            let guard = self.creation.locks.acquire_shared_catalog(
                SharedCatalogLock::Tuple {
                    class_id: address.class_id,
                    oid: address.object_id,
                },
                RelationLockMode::Exclusive,
            )?;
            self.creation.locks.refresh_shared_catalog()?;
            let current = self.foreign_grant_target(statement.kind, name)?;
            if current.incarnation() != initial.incarnation() {
                return Err(statement.kind.missing(name));
            }
            guard.retain();
        }
        let mut command_roles = ACLCommandRoles::default();
        let candidate = prepare_role_dependencies_with_notices(
            &RoleLockContext {
                roles: self.creation.roles,
                session: self.creation.locks,
            },
            || {
                self.creation
                    .runtime
                    .fence_catalog_writer_and_refresh_snapshot()
            },
            |notices| self.foreign_acl_candidate(statement, &mut command_roles, notices),
            |notice| self.notices.push(notice),
        )?;
        for target in candidate.value {
            target.publish(self.registry, self.catalog, self.changes)?;
        }
        Ok(())
    }

    fn foreign_grant_target(
        &self,
        kind: ForeignUsageTarget,
        name: &str,
    ) -> Result<ForeignTarget, SQLError> {
        ForeignTarget::lookup(kind, self.registry, name).ok_or_else(|| kind.missing(name))
    }

    fn foreign_acl_candidate<'a>(
        &'a self,
        statement: &GrantForeignUsageStmt,
        command: &mut ACLCommandRoles,
        notices: &mut Vec<SQLNotice>,
    ) -> Result<RoleDependencyCandidate<'a, Vec<ForeignTarget>>, SQLError> {
        let roles = self.creation.roles.role_definitions();
        let subjects = command.resolve_validated(
            self.creation.names,
            &roles,
            &statement.grantees,
            statement.grantor.as_ref(),
            |subjects| {
                validate_grantor(
                    subjects.requested_grantor.as_deref(),
                    &subjects.current_user,
                    &roles,
                )?;
                for grantee in &subjects.grantees {
                    if let Some(name) = grantee.role_name() {
                        uqa_sql::catalog::roles::require_role_exists(&roles, name)?;
                    }
                }
                Ok(())
            },
        )?;
        let grantees = object_acl::bind_grantees(&subjects.grantees, &roles)?;
        let kind = statement.kind.object_kind();
        let usage = uqa_sql::catalog::security::type_privileges::requested_usage(
            &statement.privileges,
            kind,
        )?;
        let memberships = self.creation.roles.role_memberships();
        let grant = UsageGrantRoles {
            roles: &roles,
            memberships: &memberships,
            current: &subjects.current_user,
            grantees: &grantees,
        };
        let mut targets: Vec<ForeignTarget> = Vec::new();
        let mut dependencies = BTreeSet::new();
        for name in &statement.names {
            let stored = self.foreign_grant_target(statement.kind, name)?;
            let mut object = targets
                .iter()
                .position(|entry| entry.address() == stored.address())
                .map_or(stored, |index| targets.remove(index));
            let (owner, before) = object.usage_acl();
            let acl = UsagePrivilegeObject {
                owner,
                acl: before.as_deref(),
                default: ObjectACLDefault::OwnerOnly,
                kind,
                name,
            }
            .change(statement, usage, &grant, notices)?;
            object_acl::added_acl_roles(
                (owner, before.as_deref()),
                (owner, Some(&acl)),
                &roles,
                kind,
                &mut dependencies,
            )?;
            object.set_usage_acl(Some(acl))?;
            targets.push(object);
        }
        Ok(RoleDependencyCandidate {
            value: targets,
            roles,
            memberships,
            dependencies,
        })
    }
}
