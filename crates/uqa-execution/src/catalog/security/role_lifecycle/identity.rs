//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Allocate public role OIDs independently from durable role incarnations.

use super::super::roles::locking::ROLE_CATALOG_CLASS_ID;
use super::context::RoleExecutionContext;
use crate::row_locks::{shared_objects::SharedCatalogLock, RelationLockMode};
use uqa_sql::{catalog::roles::RoleDefinition, SQLError};

pub(super) const MEMBERSHIP_CATALOG_CLASS_ID: u32 = 1261;

pub(super) fn reserve_membership_oid(
    context: &RoleExecutionContext<'_>,
    staged: &std::collections::BTreeSet<i64>,
    allocate: impl FnMut() -> Result<i64, SQLError>,
) -> Result<i64, SQLError> {
    let assigned = |oid| {
        let _roles = context.analysis.roles.role_definitions();
        let memberships = context.analysis.roles.role_memberships();
        staged.contains(&oid)
            || memberships
                .grants()
                .values()
                .any(|membership| membership.oid == oid)
    };
    crate::catalog::identity::reserve_catalog_oid(
        context.locks,
        MEMBERSHIP_CATALOG_CLASS_ID,
        "role membership",
        |oid| Ok(assigned(oid)),
        allocate,
    )
}

/// The next OID of the database's counter, for a role or a role membership.
pub(super) fn allocate_oid(context: &RoleExecutionContext<'_>) -> Result<i64, SQLError> {
    context.locks.next_catalog_oid().map(i64::from)
}

pub(super) fn reserve_definition(
    context: &RoleExecutionContext<'_>,
    statement: &uqa_sql::ast::CreateRoleStmt,
) -> Result<RoleDefinition, SQLError> {
    if context
        .analysis
        .roles
        .role_definitions()
        .contains_key(&statement.name)
    {
        return Err(SQLError::Routine {
            sqlstate: "42710".into(),
            message: format!("role \"{}\" already exists", statement.name),
        });
    }
    let name_guard = context.locks.acquire_shared_catalog(
        SharedCatalogLock::Name {
            class_id: ROLE_CATALOG_CLASS_ID,
            name: &statement.name,
        },
        RelationLockMode::AccessExclusive,
    )?;
    context.locks.refresh_shared_catalog()?;
    if context
        .analysis
        .roles
        .role_definitions()
        .contains_key(&statement.name)
    {
        return Err(SQLError::Routine {
            sqlstate: "23505".into(),
            message: "duplicate key value violates unique constraint \"pg_authid_rolname_index\""
                .into(),
        });
    }
    name_guard.retain();
    reserve_oid(context, statement, || allocate_oid(context))
}

pub(super) fn reserve_oid(
    context: &RoleExecutionContext<'_>,
    statement: &uqa_sql::ast::CreateRoleStmt,
    allocate: impl FnMut() -> Result<i64, SQLError>,
) -> Result<RoleDefinition, SQLError> {
    let oid = crate::catalog::identity::reserve_catalog_oid(
        context.locks,
        ROLE_CATALOG_CLASS_ID,
        "role",
        |oid| {
            Ok(context
                .analysis
                .roles
                .role_definitions()
                .values()
                .any(|role| role.oid == oid))
        },
        allocate,
    )?;
    let object_id = crate::catalog::identity::new_nonzero_catalog_identity("role", "identity")
        .map_err(|error| SQLError::Internal(error.to_string()))?;
    let mut definition = RoleDefinition::from_create(statement, oid, object_id);
    definition.apply_credentials(
        &statement.credentials,
        context.password_settings,
        context.analysis.notices,
        context.cancellation,
    )?;
    Ok(definition)
}
