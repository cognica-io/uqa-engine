//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Database ACL publication and restoration with retained authorization guards.

use super::roles::{
    dependencies::{prepare_role_dependencies, RoleDependencyCandidate},
    locking::RoleLockContext,
};
use crate::row_locks::shared_objects::SharedObjectLockSession;
use std::{
    collections::BTreeSet,
    ops::{Deref, DerefMut},
};
use uqa_sql::catalog::security::acl_command::{ACLCommandRoles, ResolvedACLRoles};
use uqa_sql::{
    ast::GrantDatabaseStmt,
    catalog::{
        roles::{guards::RoleCatalogGuards, RoleReferenceNames},
        security::{
            acl_warning::acl_warning,
            database::{
                apply_database_acl, requested_acl_privileges, resolve_database_grant_targets,
                validate_database_acl_roles, BoundDatabaseSecurity, DatabaseAuthority,
            },
            dependencies::added_acl_roles,
        },
        DATABASE_NAME,
    },
    SQLError,
};
use uqa_storage::{CatalogFacade, StorageBackendResult};

pub const DATABASE_SECURITY_METADATA_KEY: &str = "sql_database_security_json";
pub mod input;
mod persistence;
pub(crate) use persistence::restore;
pub type DatabaseAuthorityRead<'a> = Box<dyn Deref<Target = DatabaseAuthority> + 'a>;
pub type DatabaseSecurityWrite<'a> = Box<dyn DerefMut<Target = DatabaseAuthority> + 'a>;

pub trait DatabaseSecurityRegistry {
    fn security_read(&self) -> DatabaseAuthorityRead<'_>;
    fn security_write(&self) -> DatabaseSecurityWrite<'_>;
}
pub trait DatabasePrivilegePublication {
    fn prepare_writer(&self) -> Result<(), SQLError>;
    fn refresh_catalog(&self) -> StorageBackendResult<()>;
    fn persist_security(&self, json: &str) -> Result<(), SQLError>;
    fn catalog_changed(&self);
    fn notice(&self, notice: uqa_sql::SQLNotice);
}
pub struct DatabasePrivilegeContext<'a> {
    pub names: &'a dyn RoleReferenceNames,
    pub locks: &'a dyn SharedObjectLockSession,
    pub roles: &'a dyn RoleCatalogGuards,
    pub registry: &'a dyn DatabaseSecurityRegistry,
    pub publication: &'a dyn DatabasePrivilegePublication,
}

pub fn grant_database_privileges(
    context: &DatabasePrivilegeContext<'_>,
    statement: &GrantDatabaseStmt,
) -> Result<(), SQLError> {
    context
        .publication
        .refresh_catalog()
        .map_err(|error| SQLError::Internal(format!("load database privileges: {error}")))?;
    let mut command_roles = ACLCommandRoles::default();
    let RoleDependencyCandidate {
        roles,
        memberships,
        value:
            DatabasePrivilegeCandidate {
                current,
                next,
                notice,
            },
        ..
    } = prepare_role_dependencies(
        &RoleLockContext {
            roles: context.roles,
            session: context.locks,
        },
        || context.publication.prepare_writer(),
        || prepare_privileges(context, statement, &mut command_roles),
    )?;
    if next != current {
        publish(context, next, &roles)?;
    }
    drop(memberships);
    drop(roles);
    if let Some(notice) = notice {
        context.publication.notice(notice);
    }
    Ok(())
}

pub(crate) fn remove_role_grants(
    context: &DatabasePrivilegeContext<'_>,
    targets: &BTreeSet<String>,
) -> Result<(), SQLError> {
    context.publication.prepare_writer()?;
    let roles = context.roles.role_definitions();
    let current = context.registry.security_read().clone();
    let resolved = current.resolve(&roles).map_err(SQLError::Internal)?;
    let next = uqa_sql::catalog::security::drop_owned::database(&resolved, targets)?;
    if next == resolved {
        return Ok(());
    }
    let next = BoundDatabaseSecurity::bind(&next, &roles).map_err(SQLError::Internal)?;
    publish(context, current.successor(&next)?, &roles)
}

pub(crate) fn reassign_owner(
    context: &DatabasePrivilegeContext<'_>,
    owner: uqa_core::catalog_role::RoleIdentity,
) -> Result<(), SQLError> {
    context.publication.prepare_writer()?;
    let current = context.registry.security_read().clone();
    if current.role_owner == owner {
        return Ok(());
    }
    let mut next = current.as_ref().clone();
    uqa_sql::catalog::security::object_acl::rewrite_bound_acl_owner(
        &mut next.acl,
        next.role_owner,
        owner,
        uqa_sql::catalog::security::database::DatabasePrivileges::insert,
    );
    next.role_owner = owner;
    publish(
        context,
        current.successor(&next)?,
        &context.roles.role_definitions(),
    )
}

/// Change the flag on the database tuple while its definition writer and database object lock are held.
pub fn set_login_event_flag(
    context: &DatabasePrivilegeContext<'_>,
    flag: bool,
) -> Result<(), SQLError> {
    let current = context.registry.security_read().clone();
    if current.login_event_flag() == Some(flag) {
        return Ok(());
    }
    publish(
        context,
        current.with_login_event_flag(Some(flag)),
        &context.roles.role_definitions(),
    )
}

fn publish(
    context: &DatabasePrivilegeContext<'_>,
    next: DatabaseAuthority,
    roles: &uqa_sql::catalog::roles::RoleDefinitions,
) -> Result<(), SQLError> {
    let json = persistence::encode(&next, roles, next.login_event_flag())
        .map_err(|error| SQLError::Internal(format!("serialize database privileges: {error}")))?;
    context.publication.persist_security(&json)?;
    **context.registry.security_write() = next;
    context.publication.catalog_changed();
    Ok(())
}

struct DatabasePrivilegeCandidate {
    current: DatabaseAuthority,
    next: DatabaseAuthority,
    notice: Option<uqa_sql::SQLNotice>,
}

fn prepare_privileges<'a>(
    context: &'a DatabasePrivilegeContext<'_>,
    statement: &GrantDatabaseStmt,
    command_roles: &mut ACLCommandRoles,
) -> Result<RoleDependencyCandidate<'a, DatabasePrivilegeCandidate>, SQLError> {
    resolve_database_grant_targets(&statement.databases)?;
    let roles = context.roles.role_definitions();
    let ResolvedACLRoles {
        grantees,
        current_user,
        ..
    } = command_roles.resolve_validated(
        context.names,
        &roles,
        &statement.grantees,
        statement.grantor.as_ref(),
        |resolved| {
            validate_database_acl_roles(
                statement,
                &resolved.grantees,
                resolved.requested_grantor.as_deref(),
                &resolved.current_user,
                &roles,
            )
        },
    )?;
    let privileges = requested_acl_privileges(&statement.privileges)?;
    let memberships = context.roles.role_memberships();
    let current = context.registry.security_read().clone();
    let resolved = current.resolve(&roles).map_err(SQLError::Internal)?;
    let (next, grantable) = apply_database_acl(
        statement,
        &grantees,
        &privileges,
        &current_user,
        &roles,
        &memberships,
        &resolved,
    )?;
    let notice = (grantable != privileges.len())
        .then(|| acl_warning(statement.is_grant, grantable != 0, DATABASE_NAME));
    let mut dependencies = BTreeSet::new();
    added_acl_roles(
        resolved.acl.as_deref().unwrap_or_default(),
        &resolved.role_owner,
        next.acl.as_deref().unwrap_or_default(),
        &next.role_owner,
        &mut dependencies,
    );
    let next = BoundDatabaseSecurity::bind(&next, &roles).map_err(SQLError::Internal)?;
    let next = current.successor(&next)?;
    Ok(RoleDependencyCandidate {
        value: DatabasePrivilegeCandidate {
            current,
            next,
            notice,
        },
        memberships,
        roles,
        dependencies,
    })
}

pub fn restore_database_security_from_metadata(
    context: &DatabasePrivilegeContext<'_>,
    catalog: &dyn CatalogFacade,
    allow_migration: bool,
) -> StorageBackendResult<()> {
    let roles = context.roles.role_definitions();
    let current = context.registry.security_read();
    let security = persistence::restore(catalog, &roles, allow_migration, &current)?;
    drop(current);
    drop(roles);
    **context.registry.security_write() = security;
    Ok(())
}

#[cfg(test)]
mod tests;
