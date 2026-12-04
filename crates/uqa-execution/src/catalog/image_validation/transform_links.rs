//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Validate stored transforms against the types, languages and support routines of the same catalog.

use crate::{
    catalog::{projection, selection_work::inline, CatalogReadView},
    routines::targets::RoutineTarget,
};
use std::sync::Arc;
use uqa_core::{
    memory::{BudgetedMap, MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::{
        languages::language_name,
        transforms::{TransformDirection, Transforms},
        type_references::TypeReferences,
        CatalogWork,
    },
    SQLError,
};

#[cfg(test)]
mod tests;

/// Persistent reopen checks stored declarations after all routine bodies and type definitions are installed.
pub fn validate_catalog(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<(), SQLError> {
    let d = &catalog.snapshot().definitions;
    let control = ProductionControl::new(memory, cancellation, cancellation);
    for routines in d.sql_user_functions.values() {
        cancellation.check()?;
        for routine in routines {
            cancellation.check()?;
            inline(
                d.transforms
                    .validate_routine_dependencies(&routine.def, &control, &mut ()),
            )?;
        }
    }
    if d.transforms.is_empty() {
        return Ok(());
    }
    let types = inline(super::type_dependencies::references_with_work(
        catalog.snapshot(),
        memory,
        cancellation,
        &mut (),
    ))?;
    inline(validate_targets(&d.transforms, &types, &control, &mut ()))?;
    inline(types.retire(&mut ()))?;
    inline(validate_support(catalog, memory, cancellation, &mut ()))
}

pub(super) async fn validate_targets(
    transforms: &Transforms,
    types: &TypeReferences<'_>,
    control: &ProductionControl<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    for (key, row) in transforms.iter() {
        types.checkpoint(work).await?;
        let oid = key.type_oid.get();
        if !types.accepts_declared_transform(oid)
            && !projection::builtin_accepts_transform(oid, control)?
        {
            return Err(SQLError::Internal(format!(
                "invalid target type {oid} for stored transform {}",
                row.oid
            )));
        }
        if language_name(key.language_oid.get()).is_none() {
            return Err(SQLError::Internal(format!(
                "stored transform {} references missing language {}",
                row.oid, key.language_oid
            )));
        }
    }
    Ok(())
}

pub(super) async fn validate_support(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let d = &catalog.snapshot().definitions;
    let control = ProductionControl::new(memory, cancellation, cancellation);
    let mut functions = BudgetedMap::new(memory);
    for row in d.transforms.values() {
        control.check()?;
        work.checkpoint().await?;
        let (from, to) = row.routines.oids();
        for procedure in [from, to].into_iter().filter(|&id| id != 0) {
            functions.insert(procedure, None)?;
        }
    }
    for routines in d.sql_user_functions.values() {
        work.checkpoint().await?;
        for routine in routines {
            control.check()?;
            work.checkpoint().await?;
            let oid = u32::try_from(projection::user_routine_catalog_oid(routine)?)
                .map_err(|_| SQLError::Internal("invalid stored routine OID".into()))?;
            if let Some(selected) = functions.get_mut(&oid) {
                if selected.replace(routine).is_some() {
                    return Err(SQLError::Internal(format!(
                        "duplicate transform support routine OID {oid}"
                    )));
                }
            }
        }
    }
    for (key, row) in d.transforms.iter() {
        let (from, to) = row.routines.oids();
        for (oid, direction) in [
            (from, TransformDirection::FromSQL),
            (to, TransformDirection::ToSQL),
        ] {
            control.check()?;
            work.checkpoint().await?;
            if oid == 0 {
                continue;
            }
            let target = match functions.get(&oid).copied().flatten() {
                Some(routine) => RoutineTarget::User(Arc::clone(routine)),
                None => projection::builtin_routine_identity(oid)
                    .map(RoutineTarget::Builtin)
                    .ok_or_else(|| {
                        SQLError::Internal(format!(
                            "stored transform {} references missing support function {oid}",
                            row.oid
                        ))
                    })?,
            };
            target
                .validate_transform(catalog, direction, key.type_oid, &control, work)
                .await?;
        }
    }
    for _ in functions.into_entries() {
        control.check()?;
        work.checkpoint().await?;
    }
    Ok(())
}
