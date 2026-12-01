//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind foreign ACL targets and recipients in the owning metadata transaction.

use super::ForeignCreationContext;
use crate::{
    catalog::security::roles::{
        dependencies::{prepare_role_dependencies, RoleDependencyCandidate},
        locking::RoleLockContext,
    },
    row_locks::{shared_objects::SharedCatalogLock, RelationLockMode},
    schema::foreign_server_removal::targets::ForeignTarget,
};
use std::{borrow::Cow, collections::BTreeSet};
use uqa_sql::{
    ast::{ForeignUsageTarget, GrantForeignUsageStmt},
    catalog::{
        roles::resolve_role_specification,
        security::{
            acl_command::{validate_grantor, AclCommandRoles},
            object_acl::{self, ObjectAclDefault, UsageGrantRoles, UsagePrivilegeObject},
        },
    },
    SQLError, SQLNotice,
};

struct ForeignAclChange {
    targets: Vec<ForeignTarget>,
    notices: Vec<SQLNotice>,
}

impl ForeignCreationContext<'_> {
    pub fn grant_foreign_usage(&self, statement: &GrantForeignUsageStmt) -> Result<(), SQLError> {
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
            let guard = self.creation.locks.acquire_shared_catalog(
                SharedCatalogLock::Tuple {
                    class_id: address.class_id,
                    oid: address.object_id,
                },
                RelationLockMode::AccessExclusive,
            )?;
            self.creation.locks.refresh_shared_catalog()?;
            let current = self.foreign_grant_target(statement.kind, name)?;
            if current.incarnation() != initial.incarnation() {
                return Err(statement.kind.missing(name));
            }
            guard.retain();
        }
        let mut command_roles = AclCommandRoles::default();
        let candidate = prepare_role_dependencies(
            &RoleLockContext {
                roles: self.creation.roles,
                session: self.creation.locks,
            },
            || {
                self.creation
                    .runtime
                    .fence_catalog_writer_and_refresh_snapshot()
            },
            || self.foreign_acl_candidate(statement, &mut command_roles),
        )?;
        for target in candidate.value.targets {
            match target {
                ForeignTarget::Server(server) => self.publish_server(server)?,
                ForeignTarget::Wrapper(wrapper) => self.publish_wrapper(wrapper)?,
            }
        }
        for notice in candidate.value.notices {
            self.notices.push(notice);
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
        command: &mut AclCommandRoles,
    ) -> Result<RoleDependencyCandidate<'a, ForeignAclChange>, SQLError> {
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
        if statement.is_grant && statement.grant_option && grantees.iter().any(Option::is_none) {
            return Err(SQLError::Routine {
                sqlstate: "0LP01".into(),
                message: "grant options can only be granted to roles".into(),
            });
        }
        let memberships = self.creation.roles.role_memberships();
        let grant = UsageGrantRoles {
            roles: &roles,
            memberships: &memberships,
            current: &subjects.current_user,
            grantees: &grantees,
        };
        let mut targets: Vec<ForeignTarget> = Vec::new();
        let mut notices = Vec::new();
        let mut dependencies = BTreeSet::new();
        for name in &statement.names {
            let stored = self.foreign_grant_target(statement.kind, name)?;
            let mut object = targets
                .iter()
                .position(|entry| entry.address() == stored.address())
                .map_or(stored, |index| targets.remove(index));
            let (owner, before) = match &object {
                ForeignTarget::Server(server) => (
                    server.metadata.owner,
                    server.metadata.usage_acl.as_deref().map(Cow::Borrowed),
                ),
                ForeignTarget::Wrapper(wrapper) => (wrapper.owner, wrapper.catalog_usage_acl()),
            };
            let (acl, notice) = UsagePrivilegeObject {
                owner,
                acl: before.as_deref(),
                default: ObjectAclDefault::OwnerOnly,
                kind,
                name,
            }
            .change(statement, usage, &grant)?;
            notices.extend(notice);
            object_acl::added_acl_roles(
                (owner, before.as_deref()),
                (owner, Some(&acl)),
                &roles,
                kind,
                &mut dependencies,
            )?;
            match &mut object {
                ForeignTarget::Server(server) => {
                    server.metadata.usage_acl = Some(acl);
                    server.metadata.advance_revision()?;
                }
                ForeignTarget::Wrapper(wrapper) => wrapper.usage_acl = Some(acl),
            }
            targets.push(object);
        }
        Ok(RoleDependencyCandidate {
            value: ForeignAclChange { targets, notices },
            roles,
            memberships,
            dependencies,
        })
    }
}
