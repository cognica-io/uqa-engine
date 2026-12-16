//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Rename routines inside the caller transaction and publish dependent definitions in catalog order.

use super::{
    catalog::RoutineMutationContext,
    compilation::{persisted_routine_body, StoredRoutineCompilationContext},
};
use crate::schema::{
    namespaces::NamespaceCatalogRefresh, relation_alteration::RoleTargetSchemaAccess,
};
use uqa_sql::{
    ast::{FunctionBinding, RenameRoutineStmt},
    catalog::roles::role_inherits,
    routines::{
        declaration::resolve_routine_identity_types,
        lifecycle::{
            binding::resolve_sql_routine_alter_target,
            rename::{self as analysis, RoutineRenameTarget},
            require_routine_ownership,
        },
    },
    SQLError,
};
use uqa_storage::StorageBackendResult;

pub trait RoutineRenameDependents {
    fn rewrite_schema_routine_identity(
        &self,
        target: &FunctionBinding,
        new_name: &str,
    ) -> StorageBackendResult<()>;
    fn rewrite_view_routine_identity(
        &self,
        target: &FunctionBinding,
        new_name: &str,
    ) -> StorageBackendResult<()>;
    fn rewrite_event_routine_identity(
        &self,
        target: &FunctionBinding,
        new_name: &str,
    ) -> Result<(), SQLError>;
}
pub struct RoutineRenameContext<'a> {
    pub mutation: RoutineMutationContext<'a>,
    pub refresh: &'a dyn NamespaceCatalogRefresh,
    pub schemas: &'a dyn RoleTargetSchemaAccess,
    pub compilation: StoredRoutineCompilationContext<'a>,
    pub dependents: &'a dyn RoutineRenameDependents,
}

pub fn rename_sql_routine(
    context: &RoutineRenameContext<'_>,
    stmt: &RenameRoutineStmt,
) -> Result<(), SQLError> {
    context.mutation.writer.prepare_writer()?;
    context.refresh.refresh_catalog().map_err(|error| {
        SQLError::Internal(format!(
            "synchronize catalogs before routine rename: {error}"
        ))
    })?;
    let registry = context.mutation.registry.routine_snapshot();
    let target = resolve_routine_rename_target(context, stmt, &registry)?;
    if stmt.set_schema && target.old_name == target.new_name {
        return Ok(());
    }
    publish_rename(context, registry, &target)
}

fn publish_rename(
    context: &RoutineRenameContext<'_>,
    registry: uqa_sql::routines::registry::RoutineRegistry,
    target: &RoutineRenameTarget,
) -> Result<(), SQLError> {
    let previous = registry.clone();
    let mut renamed_registry = analysis::move_routine_registry_entry(registry, target)?;
    super::catalog::revision::renamed(&mut renamed_registry, &target.new_name, &target.binding)?;
    **context.mutation.registry.routines_write() = renamed_registry;

    let rewritten_registry =
        rewrite_routine_owned_dependency_identity(context, &target.binding, &target.new_name)?;
    **context.mutation.registry.routines_write() = rewritten_registry.clone();
    context
        .dependents
        .rewrite_schema_routine_identity(&target.binding, &target.new_name)
        .map_err(|error| {
            crate::storage_errors::storage_error("rewrite schema routine dependencies", &error)
        })?;
    context
        .dependents
        .rewrite_view_routine_identity(&target.binding, &target.new_name)
        .map_err(|error| {
            crate::storage_errors::storage_error("rewrite view routine dependencies", &error)
        })?;
    context
        .dependents
        .rewrite_event_routine_identity(&target.binding, &target.new_name)?;
    context
        .mutation
        .publication
        .persist_routine_definitions(&rewritten_registry)?;
    super::catalog::publication::record_changes(
        context.mutation.changes,
        &previous,
        &rewritten_registry,
    );
    context.mutation.changes.catalog_registry_changed();
    Ok(())
}

/// Move every overload registered under `registry_key` into `schema` while its schema is renamed: each keeps its signature, body and identity, and the definitions that call it are rewritten to the new name. The statement already checked the schema's ownership, so no routine ownership is required.
pub fn relocate_sql_routines(
    context: &RoutineRenameContext<'_>,
    registry_key: &str,
    schema: &str,
) -> Result<(), SQLError> {
    while context
        .mutation
        .registry
        .routine_snapshot()
        .get(registry_key)
        .is_some_and(|v| !v.is_empty())
    {
        relocate_overload(context, registry_key, 0, schema)?;
    }
    Ok(())
}

/// Extension membership identifies a single overload, even if other signatures share its name.
pub(crate) fn relocate_extension_routine(
    context: &RoutineRenameContext<'_>,
    object_id: [u8; 16],
    source: &str,
    schema: &str,
) -> Result<bool, SQLError> {
    let registry = context.mutation.registry.routine_snapshot();
    let (key, position) = registry
        .iter()
        .find_map(|(key, overloads)| {
            overloads
                .iter()
                .position(|function| function.def.object_id == Some(object_id))
                .map(|position| (key, position))
        })
        .ok_or_else(|| {
            SQLError::Internal("extension routine disappeared during relocation".into())
        })?;
    if analysis::routine_rename_identity(key)?.schema != source {
        return Ok(false);
    }
    relocate_overload(context, key, position, schema)?;
    Ok(true)
}

fn relocate_overload(
    context: &RoutineRenameContext<'_>,
    key: &str,
    position: usize,
    schema: &str,
) -> Result<(), SQLError> {
    let registry = context.mutation.registry.routine_snapshot();
    let function = registry
        .get(key)
        .and_then(|overloads| overloads.get(position))
        .ok_or_else(|| {
            SQLError::Internal(format!("routine {key} disappeared during relocation"))
        })?;
    let identity = analysis::routine_rename_identity(key)?;
    let destination = uqa_core::RelationIdentity::new(schema, &identity.name);
    let target = analysis::finish_routine_rename_target(
        true,
        key.to_owned(),
        position,
        &function.def,
        destination,
        &registry,
        context.mutation.names,
    )?;
    publish_rename(context, registry, &target)
}

fn resolve_routine_rename_target(
    context: &RoutineRenameContext<'_>,
    stmt: &RenameRoutineStmt,
    registry: &uqa_sql::routines::registry::RoutineRegistry,
) -> Result<RoutineRenameTarget, SQLError> {
    let requested_types = resolve_routine_identity_types(
        context.compilation.analysis.types,
        stmt.arg_types.as_deref(),
        &stmt.arg_type_references,
        "ALTER routine RENAME",
    )?;
    let (old_name, position) = resolve_sql_routine_alter_target(
        context.mutation.names,
        registry,
        &stmt.name,
        requested_types.as_deref(),
        stmt.kind,
    )?;
    let function = registry
        .get(&old_name)
        .and_then(|overloads| overloads.get(position))
        .ok_or_else(|| {
            SQLError::Internal(format!(
                "resolved ALTER routine target `{old_name}` disappeared before rename"
            ))
        })?;
    let old_identity = analysis::routine_rename_identity(&old_name)?;
    let destination = analysis::routine_destination(stmt, &old_identity)?;
    if stmt.set_schema
        && context
            .mutation
            .names
            .schema_security(&destination.schema)
            .is_none()
    {
        return Err(SQLError::Routine {
            sqlstate: "3F000".into(),
            message: format!("schema \"{}\" does not exist", destination.schema),
        });
    }
    let current_user = context.mutation.names.current_role();
    let roles = context.mutation.roles.role_definitions();
    let memberships = context.mutation.roles.role_memberships();
    // `AlterObjectRename_internal` names the routine as a function, by its catalog name.
    require_routine_ownership(
        "function",
        &uqa_sql::routines::routine_local_name(&function.def.name)?,
        role_inherits(
            &roles,
            &memberships,
            &current_user,
            &uqa_sql::routines::security::bound_routine_owner(&function.def)?,
        ),
    )?;
    drop(memberships);
    drop(roles);
    context
        .schemas
        .require_schema_create(&destination.schema, &current_user)?;
    analysis::finish_routine_rename_target(
        stmt.set_schema,
        old_name,
        position,
        &function.def,
        destination,
        registry,
        context.mutation.names,
    )
}

fn rewrite_routine_owned_dependency_identity(
    context: &RoutineRenameContext<'_>,
    target: &FunctionBinding,
    new_name: &str,
) -> Result<uqa_sql::routines::registry::RoutineRegistry, SQLError> {
    let registry = context.mutation.registry.routine_snapshot();
    let mut rewritten = registry.clone();
    for (name, overloads) in &registry {
        let mut next_overloads = None;
        for (index, function) in overloads.iter().enumerate() {
            let mut def = function.def.clone();
            let changed =
                analysis::rewrite_routine_owned_dependency_identity(&mut def, target, new_name)?;
            if changed {
                let body = persisted_routine_body(&context.compilation, &def)?;
                next_overloads.get_or_insert_with(|| overloads.clone())[index] =
                    super::catalog::revision::replacement(def, body)?;
            }
        }
        if let Some(overloads) = next_overloads {
            rewritten.insert(name.clone(), overloads)?;
        }
    }
    Ok(rewritten)
}
