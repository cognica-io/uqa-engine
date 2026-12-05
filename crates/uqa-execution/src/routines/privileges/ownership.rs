//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain the selected routine and new role identities across ownership waits.

use super::RoutinePrivilegeContext;
use crate::{
    catalog::security::roles::{
        dependencies::{prepare_role_owner, RoleDependencyCandidate},
        locking::RoleLockContext,
    },
    row_locks::{shared_objects::SharedCatalogLock, RelationLockMode},
};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::AlterRoutineOwnerStmt,
    catalog::dependencies::PROCEDURE_CLASS,
    catalog::roles::{
        identity::RoleBinding, require_set_role, resolve_role_specification, role_inherits,
    },
    catalog::security::ownership::OwnerChangeAuthority,
    routines::{
        declaration::resolve_alter_routine_identity_types,
        lifecycle::{binding::resolve_sql_routine_alter_target, require_routine_ownership},
        security as analysis,
    },
    SQLError,
};

pub fn alter_sql_routine_owner(
    context: &RoutinePrivilegeContext<'_>,
    stmt: &AlterRoutineOwnerStmt,
) -> Result<(), SQLError> {
    let locks = RoleLockContext {
        roles: context.catalog.roles,
        session: context.locks,
    };
    let owner = locks.bind(&resolve_role_specification(
        context.role_names,
        &stmt.new_owner,
    ))?;
    let identity = analysis::routine_owner_identity(stmt);
    let requested_types = resolve_alter_routine_identity_types(context.types, &identity)?;
    let target = lock_owner_target(context, stmt, requested_types.as_deref())?;
    change_routine_owner(context, &target, &stmt.name, &owner)
}

pub(crate) fn change_routine_owner(
    context: &RoutinePrivilegeContext<'_>,
    target: &uqa_sql::routines::SQLRoutine,
    display_name: &str,
    owner: &RoleBinding,
) -> Result<(), SQLError> {
    let current_user = context.catalog.names.current_role();
    let RoleDependencyCandidate {
        roles,
        memberships,
        value,
        ..
    } = prepare_role_owner(
        RoleLockContext {
            roles: context.catalog.roles,
            session: context.locks,
        },
        owner,
        || context.catalog.writer.prepare_writer(),
        |roles, memberships, new_owner| {
            let registry = context.catalog.registry.routines_write();
            let (name, position, existing) = registry
                .iter()
                .find_map(|(name, overloads)| {
                    overloads
                        .iter()
                        .enumerate()
                        .find_map(|(position, routine)| {
                            (routine.def.object_id == target.def.object_id)
                                .then_some((name, position, routine))
                        })
                })
                .ok_or_else(|| SQLError::Routine {
                    sqlstate: "42883".into(),
                    message: format!("routine {display_name} does not exist"),
                })?;
            let previous_owner = analysis::bound_routine_owner(&existing.def)?;
            if previous_owner == owner.identity() {
                return Ok(None);
            }
            // `AlterObjectOwner_internal` names the routine as a function, by its catalog name.
            require_routine_ownership(
                "function",
                &uqa_sql::routines::routine_local_name(&existing.def.name)?,
                role_inherits(roles, memberships, &current_user, &previous_owner),
            )?;
            require_set_role(roles, memberships, &current_user, new_owner)?;
            let relation = RelationIdentity::from_legacy_name(name).map_err(|error| {
                SQLError::Internal(format!("resolve routine owner target: {error}"))
            })?;
            OwnerChangeAuthority {
                roles,
                memberships,
                current_user: &current_user,
                new_owner,
            }
            .require_schema_create(context.schemas, &relation.schema)?;
            let mut def = existing.def.clone();
            analysis::rewrite_routine_acl_owner(&mut def, previous_owner, owner.identity());
            def.owner = Some(owner.identity());
            let mut next = registry.clone();
            next.edit(name, |overloads| {
                overloads[position] =
                    super::super::catalog::revision::replacement(def, existing.body.clone())?;
                Ok(())
            })?
            .expect("resolved routine key");
            Ok(Some((registry, next)))
        },
    )?;
    let Some((mut registry, next)) = value else {
        return Ok(());
    };
    context
        .catalog
        .publication
        .persist_routine_definitions(&next)?;
    super::super::catalog::publication::record_changes(context.catalog.changes, &registry, &next);
    **registry = next;
    drop(registry);
    drop(memberships);
    drop(roles);
    context.catalog.changes.catalog_registry_changed();
    Ok(())
}

fn lock_owner_target(
    context: &RoutinePrivilegeContext<'_>,
    stmt: &AlterRoutineOwnerStmt,
    types: Option<&[String]>,
) -> Result<uqa_sql::routines::SQLRoutine, SQLError> {
    let resolve = || {
        let registry = context.catalog.registry.routine_snapshot();
        let (name, position) = resolve_sql_routine_alter_target(
            context.catalog.names,
            &registry,
            &stmt.name,
            types,
            stmt.kind,
        )?;
        Ok::<_, SQLError>(registry[&name][position].clone())
    };
    loop {
        let initial = resolve()?;
        let oid = crate::catalog::projection::user_routine_catalog_oid(&initial)?;
        let guard = context.locks.acquire_shared_catalog(
            SharedCatalogLock::Object {
                class_id: PROCEDURE_CLASS,
                oid: u32::try_from(oid)
                    .map_err(|_| SQLError::Internal("invalid routine OID".into()))?,
            },
            RelationLockMode::AccessExclusive,
        )?;
        context.locks.refresh_shared_catalog()?;
        let current = resolve()?;
        if initial.def.object_id == current.def.object_id {
            guard.retain();
            return Ok(current);
        }
    }
}
