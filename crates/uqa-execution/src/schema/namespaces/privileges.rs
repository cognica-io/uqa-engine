//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Schema grant and revoke publication while retaining live authorization and registry guards.

use super::{
    NamespaceCatalogChanges, NamespaceCatalogRefresh, SchemaRegistryWrite,
    SchemaSecurityPersistence, SchemaStatementWriter,
};
use crate::{
    catalog::security::roles::{
        dependencies::{prepare_role_dependencies, RoleDependencyCandidate},
        locking::RoleLockContext,
        RoleCatalogGuards,
    },
    row_locks::shared_objects::SharedObjectLockSession,
};
use std::{collections::BTreeSet, ops::Deref};
use uqa_sql::catalog::roles::RoleDefinitions;
use uqa_sql::catalog::security::acl_command::{ACLCommandRoles, ResolvedACLRoles};
use uqa_sql::catalog::security::schema_registry::SchemaRegistry;
use uqa_sql::{
    ast::GrantSchemaStmt,
    catalog::{
        roles::RoleReferenceNames,
        security::{
            acl_warning::acl_warning,
            dependencies::added_acl_roles,
            schema::{
                apply_schema_acl, requested_acl_privileges, resolve_schema_grant_targets,
                validate_schema_acl_roles,
            },
            BoundSchemaSecurity,
        },
    },
    SQLError,
};

pub type SchemaRegistryRead<'a> = Box<dyn Deref<Target = SchemaRegistry> + 'a>;
pub trait SchemaPrivilegeRegistry {
    fn schemas_read(&self) -> SchemaRegistryRead<'_>;
    fn schemas_write(&self) -> SchemaRegistryWrite<'_>;
}
pub trait SchemaPrivilegeNotices {
    fn schema_privilege_notice(&self, notice: uqa_sql::SQLNotice);
}
pub struct SchemaPrivilegeContext<'a> {
    pub writer: &'a dyn SchemaStatementWriter,
    pub locks: &'a dyn SharedObjectLockSession,
    pub tuples: super::locking::SchemaLockContext<'a>,
    pub refresh: &'a dyn NamespaceCatalogRefresh,
    pub session: &'a dyn RoleReferenceNames,
    pub roles: &'a dyn RoleCatalogGuards,
    pub registry: &'a dyn SchemaPrivilegeRegistry,
    pub persistence: &'a dyn SchemaSecurityPersistence,
    pub notices: &'a dyn SchemaPrivilegeNotices,
    pub changes: &'a dyn NamespaceCatalogChanges,
}

pub fn grant_schema_privileges(
    context: &SchemaPrivilegeContext<'_>,
    statement: &GrantSchemaStmt,
    grants: &mut crate::catalog::extensions::privileges::GrantTargets,
) -> Result<(), SQLError> {
    context
        .refresh
        .refresh_catalog()
        .map_err(|error| SQLError::Internal(format!("load schemas for privileges: {error}")))?;
    let mut targets = Vec::new();
    for name in &statement.schemas {
        resolve_schema_grant_targets(&context.registry.schemas_read(), std::slice::from_ref(name))?;
        context
            .tuples
            .bind_lifetime(name, crate::row_locks::RelationLockMode::AccessShare)?
            .ok_or_else(|| super::locking::missing(name))?;
        if !targets.contains(name) {
            targets.push(name.clone());
        }
    }
    let mut command_roles = ACLCommandRoles::default();
    {
        let roles = context.roles.role_definitions();
        resolve_roles(context, statement, &mut command_roles, &roles)?;
    }
    let privileges = requested_acl_privileges(&statement.privileges)?;
    context.tuples.catalog_write()?;
    for name in targets {
        let RoleDependencyCandidate {
            roles,
            memberships,
            value,
            ..
        } = prepare_role_dependencies(
            &RoleLockContext {
                roles: context.roles,
                session: context.locks,
            },
            || context.writer.prepare_writer(),
            || prepare_privileges(context, statement, &name, &privileges, &mut command_roles),
        )?;
        drop(memberships);
        drop(roles);
        grants.object(uqa_sql::catalog::dependencies::ObjectAddress::whole(
            uqa_sql::catalog::dependencies::NAMESPACE_CLASS,
            u32::try_from(value.before.oid).map_err(|err| SQLError::Internal(err.to_string()))?,
        ));
        publish(context, name, value.before, value.security)?;
        if let Some(notice) = value.notice {
            context.notices.schema_privilege_notice(notice);
        }
    }
    Ok(())
}

pub(crate) fn remove_role_grants(
    context: &SchemaPrivilegeContext<'_>,
    name: &str,
    oid: u32,
    targets: &BTreeSet<String>,
) -> Result<(), SQLError> {
    let Some(bound) = context
        .tuples
        .bind_lifetime(name, crate::row_locks::RelationLockMode::AccessShare)?
    else {
        return Ok(());
    };
    if super::locking::tuple(&bound)?.oid != i64::from(oid) {
        return Ok(());
    }
    context.tuples.catalog_write()?;
    context.writer.prepare_writer()?;
    let roles = context.roles.role_definitions();
    let current = context
        .registry
        .schemas_read()
        .get(name)
        .cloned()
        .ok_or_else(|| super::locking::missing(name))?;
    let before = super::locking::tuple(&current)?;
    let resolved = current.resolve(&roles).map_err(SQLError::Internal)?;
    let next = uqa_sql::catalog::security::drop_owned::schema(&resolved, targets)?;
    if next == resolved {
        return Ok(());
    }
    let security = BoundSchemaSecurity::bind(&next, &roles).map_err(SQLError::Internal)?;
    drop(roles);
    publish(context, name.to_owned(), before, security)
}

fn publish(
    context: &SchemaPrivilegeContext<'_>,
    name: String,
    before: uqa_core::catalog_schema::SchemaTupleIdentity,
    mut security: BoundSchemaSecurity,
) -> Result<(), SQLError> {
    context.tuples.replace(&name, before)?;
    security.tuple = Some(super::identity::replace_tuple(
        context.tuples.catalog,
        before,
    )?);
    context.persistence.persist_security(&name, &security)?;
    context.registry.schemas_write().insert(name, security)?;
    context.changes.namespace_catalog_changed();
    Ok(())
}

struct SchemaPrivilegeCandidate {
    before: uqa_core::catalog_schema::SchemaTupleIdentity,
    security: BoundSchemaSecurity,
    notice: Option<uqa_sql::SQLNotice>,
}

fn prepare_privileges<'a>(
    context: &'a SchemaPrivilegeContext<'_>,
    statement: &GrantSchemaStmt,
    name: &str,
    privileges: &[uqa_sql::catalog::security::schema::SchemaACLPrivilege],
    command_roles: &mut ACLCommandRoles,
) -> Result<RoleDependencyCandidate<'a, SchemaPrivilegeCandidate>, SQLError> {
    let roles = context.roles.role_definitions();
    let ResolvedACLRoles {
        grantees,
        current_user,
        ..
    } = resolve_roles(context, statement, command_roles, &roles)?;

    let memberships = context.roles.role_memberships();
    let current = context
        .registry
        .schemas_read()
        .get(name)
        .cloned()
        .ok_or_else(|| super::locking::missing(name))?;
    let before = super::locking::tuple(&current)?;
    let resolved = current.resolve(&roles).map_err(SQLError::Internal)?;
    let (next, grantable) = apply_schema_acl(
        statement,
        &grantees,
        privileges,
        &current_user,
        &roles,
        &memberships,
        &resolved,
    )?;
    let notice = (grantable != privileges.len())
        .then(|| acl_warning(statement.is_grant, grantable != 0, name));
    let mut dependencies = BTreeSet::new();
    added_acl_roles(
        resolved.acl.as_deref().unwrap_or_default(),
        &resolved.role_owner,
        next.acl.as_deref().unwrap_or_default(),
        &next.role_owner,
        &mut dependencies,
    );
    let security = BoundSchemaSecurity::bind(&next, &roles).map_err(SQLError::Internal)?;
    Ok(RoleDependencyCandidate {
        value: SchemaPrivilegeCandidate {
            before,
            security,
            notice,
        },
        memberships,
        roles,
        dependencies,
    })
}

fn resolve_roles(
    context: &SchemaPrivilegeContext<'_>,
    statement: &GrantSchemaStmt,
    command_roles: &mut ACLCommandRoles,
    roles: &RoleDefinitions,
) -> Result<ResolvedACLRoles, SQLError> {
    command_roles.resolve_validated(
        context.session,
        roles,
        &statement.grantees,
        statement.grantor.as_ref(),
        |resolved| {
            validate_schema_acl_roles(
                statement,
                &resolved.grantees,
                resolved.requested_grantor.as_deref(),
                &resolved.current_user,
                roles,
            )
        },
    )
}
