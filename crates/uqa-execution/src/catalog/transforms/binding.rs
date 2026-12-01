//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind existing function identities and verify their owners, privileges, and declared SQL signatures.

use super::{error, TransformContext};
use crate::{
    catalog::{projection, CatalogReadView},
    routines::targets::{RoutineTarget, RoutineTargets},
    row_locks::{shared_objects::SharedCatalogLock, RelationLockMode},
};
use std::{num::NonZeroU32, sync::Arc};
use uqa_core::{catalog_role::RoleIdentity, Value};
use uqa_sql::{
    ast::{AlterRoutineKind, FunctionVolatility, RoutineTarget as WrittenRoutine},
    catalog::{
        dependencies::PROCEDURE_CLASS,
        transforms::{TransformDirection, TransformFunction},
    },
    routines::{
        declaration::{resolve_routine_identity_types, result_type_name},
        lifecycle::routine_name_display,
        security::bound_routine_owner,
    },
    SQLError,
};

#[derive(Clone, Copy)]
pub(super) struct SupportRoutine {
    pub oid: u32,
    pub temporary: bool,
}

pub(super) fn routine(
    context: &TransformContext<'_>,
    written: &WrittenRoutine,
    type_oid: NonZeroU32,
    direction: TransformDirection,
) -> Result<SupportRoutine, SQLError> {
    let types = resolve_routine_identity_types(
        context.routine_types,
        written.arg_types.as_deref(),
        &written.arg_type_references,
        "CREATE TRANSFORM",
    )?;
    let retained = context.catalog.catalog_read_view();
    let available = RoutineTargets::collect(
        &retained.snapshot().definitions.sql_user_functions,
        &retained,
    )?;
    let index = available.named(
        &retained,
        context.routine_names,
        &written.name,
        types.as_deref(),
        AlterRoutineKind::Function,
    )?;
    let selected = &available.identities[index];
    let oid = selected.oid;
    let locks = context.types.identities.locks;
    let guard = locks.acquire_shared_catalog(
        SharedCatalogLock::Object {
            class_id: PROCEDURE_CLASS,
            oid,
        },
        RelationLockMode::AccessShare,
    )?;
    locks.refresh_shared_catalog()?;
    let catalog = context.catalog.catalog_read_view();
    let current = match &available.targets[index] {
        RoutineTarget::User(original) => {
            let routine = catalog
                .sql_function_by_oid(oid)?
                .filter(|routine| routine.def.object_id == original.def.object_id)
                .ok_or_else(|| {
                    error(
                        "42883",
                        format!(
                            "function {} does not exist",
                            routine_name_display(&written.name)
                        ),
                    )
                })?;
            RoutineTarget::User(Arc::clone(routine))
        }
        RoutineTarget::Builtin(identity) => RoutineTarget::Builtin(*identity),
    };
    let (owner, temporary) = match &current {
        RoutineTarget::User(function) => (
            bound_routine_owner(&function.def)?,
            crate::routines::catalog::temporary_routine_name(&function.def.name),
        ),
        RoutineTarget::Builtin(_) => (RoleIdentity::BOOTSTRAP, false),
    };
    if !context
        .types
        .binding
        .authority
        .current_user_has_role_privileges(&owner)
    {
        return Err(error(
            "42501",
            format!(
                "must be owner of function {}",
                routine_name_display(&written.name)
            ),
        ));
    }
    let permitted = crate::catalog::security::routine_inquiry::has_function_privilege_value(
        &context.catalog,
        &[Value::Int(i64::from(oid)), Value::Str("EXECUTE".into())],
    )?;
    if permitted != Value::Bool(true) {
        return Err(error(
            "42501",
            format!(
                "permission denied for function {}",
                routine_name_display(&written.name)
            ),
        ));
    }
    crate::catalog::selection_work::inline(current.validate_transform(
        &catalog,
        direction,
        type_oid,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))?;
    guard.retain();
    Ok(SupportRoutine { oid, temporary })
}

impl RoutineTarget {
    pub(crate) async fn validate_transform(
        &self,
        catalog: &CatalogReadView,
        direction: TransformDirection,
        type_oid: NonZeroU32,
        control: &uqa_core::memory::ProductionControl<'_>,
        work: &mut (impl uqa_sql::catalog::CatalogWork + Send),
    ) -> Result<(), SQLError> {
        let mut arguments = [0; 2];
        let function = match self {
            Self::User(routine) => {
                let def = &routine.def;
                // A second identity parameter already disqualifies the signature.
                let mut count = 0;
                for parameter in &def.params {
                    control.check()?;
                    work.checkpoint().await?;
                    if uqa_sql::ast::CreateFunction::is_identity_param(parameter) {
                        arguments[count] = projection::catalog_routine_type_oid_with_control(
                            catalog,
                            &parameter.type_name,
                            control,
                        )?;
                        count += 1;
                        if count == arguments.len() {
                            break;
                        }
                    }
                }
                TransformFunction {
                    return_type: projection::catalog_routine_type_oid_with_control(
                        catalog,
                        result_type_name(def),
                        control,
                    )?,
                    argument_types: &arguments[..count],
                    volatile: def.volatility == FunctionVolatility::Volatile,
                    normal: !def.is_procedure,
                    returns_set: def.returns_set(),
                }
            }
            Self::Builtin(identity) => {
                let definition = projection::builtin_routine_by_oid(i64::from(identity.oid));
                TransformFunction {
                    return_type: definition.map_or(25, |entry| entry.return_type),
                    argument_types: identity.argument_types,
                    volatile: definition.is_some_and(|entry| entry.volatility == "v"),
                    normal: identity.kind == 'f',
                    returns_set: definition
                        .is_some_and(projection::BuiltinRoutineCatalogEntry::returns_set),
                }
            }
        };
        function.validate(direction, type_oid)
    }
}
