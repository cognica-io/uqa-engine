//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind existing function identities and verify their owners, privileges, and declared SQL signatures.

use super::{error, TypeSupportContext};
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
pub(in crate::catalog) struct SupportRoutine<T> {
    pub oid: u32,
    pub temporary: bool,
    pub selection: T,
}

#[derive(Clone, Copy)]
pub(in crate::catalog) enum Usage {
    Cast,
    IndexSupport,
    Transform,
}

pub(in crate::catalog) fn routine<T>(
    context: &TypeSupportContext<'_>,
    written: &WrittenRoutine,
    usage: Usage,
    validate: impl FnOnce(&RoutineTarget, &CatalogReadView, u32) -> Result<T, SQLError>,
) -> Result<SupportRoutine<T>, SQLError> {
    let types = resolve_routine_identity_types(
        context.routine_types,
        written.arg_types.as_deref(),
        &written.arg_type_references,
        match usage {
            Usage::Cast => "CREATE CAST",
            Usage::IndexSupport => "operator class support function",
            Usage::Transform => "CREATE TRANSFORM",
        },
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
    bind(
        context,
        &written.name,
        &available,
        index,
        matches!(usage, Usage::Transform),
        validate,
    )
}

/// Select a procedure when the owning object has already resolved its argument OIDs.
pub(in crate::catalog) fn operator_routine(
    context: &TypeSupportContext<'_>,
    name: &str,
    arguments: &[i64],
) -> Result<SupportRoutine<SupportSignature>, SQLError> {
    let retained = context.catalog.catalog_read_view();
    let available = RoutineTargets::collect(
        &retained.snapshot().definitions.sql_user_functions,
        &retained,
    )?;
    let display = arguments
        .iter()
        .map(|&oid| {
            let oid = u32::try_from(oid)
                .map_err(|_| SQLError::Internal("invalid operator argument type".into()))?;
            context.routine_types.format_type_oid(oid)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let index = uqa_sql::routines::security::grants::targets::named(
        context.routine_names,
        &available.identities,
        name,
        Some(arguments),
        Some(&display),
        AlterRoutineKind::Function,
    )?;
    let selected = bind(
        context,
        name,
        &available,
        index,
        false,
        |target, catalog, _| {
            super::super::selection_work::inline(target.support_signature(
                catalog,
                &uqa_core::memory::ProductionControl::uncontrolled(),
                &mut (),
            ))
        },
    )?;
    require_execute(context, name, selected.oid)?;
    Ok(selected)
}

fn bind<T>(
    context: &TypeSupportContext<'_>,
    name: &str,
    available: &RoutineTargets,
    index: usize,
    owner_required: bool,
    validate: impl FnOnce(&RoutineTarget, &CatalogReadView, u32) -> Result<T, SQLError>,
) -> Result<SupportRoutine<T>, SQLError> {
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
                        format!("function {} does not exist", routine_name_display(name)),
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
    if owner_required {
        require_owner(context, name, &owner)?;
        require_execute(context, name, oid)?;
    }
    let selection = validate(&current, &catalog, oid)?;
    guard.retain();
    Ok(SupportRoutine {
        oid,
        temporary,
        selection,
    })
}

fn require_owner(
    context: &TypeSupportContext<'_>,
    name: &str,
    owner: &RoleIdentity,
) -> Result<(), SQLError> {
    if !context
        .types
        .binding
        .authority
        .current_user_has_role_privileges(owner)
    {
        return Err(error(
            "42501",
            format!("must be owner of function {}", routine_name_display(name)),
        ));
    }
    Ok(())
}

fn require_execute(context: &TypeSupportContext<'_>, name: &str, oid: u32) -> Result<(), SQLError> {
    let permitted = crate::catalog::security::routine_inquiry::has_function_privilege_value(
        &context.catalog,
        &[Value::Int(i64::from(oid)), Value::Str("EXECUTE".into())],
    )?;
    if permitted != Value::Bool(true) {
        return Err(error(
            "42501",
            format!(
                "permission denied for function {}",
                routine_name_display(name)
            ),
        ));
    }
    Ok(())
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
        self.support_signature(catalog, control, work)
            .await?
            .as_function()
            .validate(direction, type_oid)
    }

    pub(crate) async fn support_signature(
        &self,
        catalog: &CatalogReadView,
        control: &uqa_core::memory::ProductionControl<'_>,
        work: &mut (impl uqa_sql::catalog::CatalogWork + Send),
    ) -> Result<SupportSignature, SQLError> {
        let mut arguments = [0; SupportSignature::WIDTH];
        let function = match self {
            Self::User(routine) => {
                let def = &routine.def;
                // Keep one excess argument to reject a signature wider than any support procedure.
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
                SupportSignature {
                    return_type: projection::catalog_routine_type_oid_with_control(
                        catalog,
                        result_type_name(def),
                        control,
                    )?,
                    arguments,
                    count,
                    volatile: def.volatility == FunctionVolatility::Volatile,
                    normal: !def.is_procedure,
                    returns_set: def.returns_set(),
                }
            }
            Self::Builtin(identity) => {
                let definition = projection::builtin_routine_by_oid(i64::from(identity.oid))
                    .ok_or_else(|| {
                        SQLError::Internal(format!(
                            "cache lookup failed for function {}",
                            identity.oid
                        ))
                    })?;
                SupportSignature {
                    return_type: definition.return_type,
                    arguments: {
                        for (slot, arg) in arguments.iter_mut().zip(identity.argument_types) {
                            *slot = *arg;
                        }
                        arguments
                    },
                    count: identity.argument_types.len().min(SupportSignature::WIDTH),
                    volatile: definition.volatility == "v",
                    normal: identity.kind == 'f',
                    returns_set: definition.returns_set(),
                }
            }
        };
        Ok(function)
    }
}

pub(crate) struct SupportSignature {
    pub return_type: i64,
    arguments: [i64; Self::WIDTH],
    count: usize,
    volatile: bool,
    pub normal: bool,
    pub returns_set: bool,
}

impl SupportSignature {
    const WIDTH: usize = {
        let cast = uqa_sql::catalog::casts::CastFunction::MAX_ARGUMENTS;
        let join = uqa_sql::catalog::operators::declared::JOIN_ARGUMENTS.len();
        if cast > join {
            cast + 1
        } else {
            join + 1
        }
    };

    pub fn arguments(&self) -> &[i64] {
        &self.arguments[..self.count]
    }

    fn as_function(&self) -> TransformFunction<'_> {
        TransformFunction {
            argument_types: self.arguments(),
            return_type: self.return_type,
            volatile: self.volatile,
            normal: self.normal,
            returns_set: self.returns_set,
        }
    }
}
