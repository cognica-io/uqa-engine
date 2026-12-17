//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind casts and transforms to types and procedures in the same catalog generation.

use crate::catalog::{projection, selection_work::inline, CatalogReadView};
use uqa_core::{
    memory::{BudgetedMap, MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::{
        casts::{binary_compatible, CastConversion},
        languages::language_name,
        transforms::TransformDirection,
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
    if d.transforms.is_empty()
        && d.casts.is_empty()
        && d.operators.is_empty()
        && d.index_support.is_empty()
    {
        return Ok(());
    }
    let types = inline(super::type_dependencies::references_with_work(
        catalog.snapshot(),
        memory,
        cancellation,
        &mut (),
    ))?;
    inline(validate_targets(d, &types, &control, &mut ()))?;
    inline(types.retire(&mut ()))?;
    inline(validate_support(catalog, memory, cancellation, &mut ()))
}

pub(super) async fn validate_targets(
    definitions: &crate::catalog::CatalogDefinitionSnapshot,
    types: &TypeReferences<'_>,
    control: &ProductionControl<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    for (_, row) in definitions.index_support.durable_entries() {
        types.checkpoint(work).await?;
        types.index_support_types(row)?;
    }
    for (_, row) in definitions.operators.durable_entries() {
        types.checkpoint(work).await?;
        types.operator_types(row)?;
    }
    for (key, row) in definitions.casts.durable_entries() {
        types.checkpoint(work).await?;
        for ty in [key.source, key.target] {
            if !types.accepts_declared_cast(ty.get()) && !projection::builtin_accepts_cast(ty.get())
            {
                return Err(SQLError::Internal(format!(
                    "invalid type {ty} for stored cast {}",
                    row.oid
                )));
            }
        }
        if matches!(row.conversion, CastConversion::Binary) {
            binary_compatible(
                &*types.binary_cast_type(key.source.get(), control)?,
                &*types.binary_cast_type(key.target.get(), control)?,
            )?;
        }
    }
    for (key, row) in definitions.transforms.durable_entries() {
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

/// Generated range casts occupy the same (source, target) and OID indexes as declared casts.
async fn check_cast_identities(
    catalog: &CatalogReadView,
    control: &ProductionControl<'_>,
    memory: &MemoryBudget,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let casts = &catalog.snapshot().definitions.casts;
    if casts.is_empty() {
        return Ok(());
    }
    let mut identities = BudgetedMap::new(memory);
    for (key, row) in casts.durable_entries() {
        control.check()?;
        work.checkpoint().await?;
        if identities.insert(row.oid.get(), ())?.is_some() {
            return Err(SQLError::Internal(format!(
                "duplicate stored cast identity {}",
                row.oid
            )));
        }
        if uqa_sql::type_resolution::builtin_casts().any(|builtin| {
            builtin.oid == row.oid.get()
                || builtin.source == key.source.get() && builtin.target == key.target.get()
        }) {
            return Err(SQLError::Internal(format!(
                "stored cast {} conflicts with a built-in cast",
                row.oid
            )));
        }
    }
    for range in catalog.ranges() {
        control.check()?;
        work.checkpoint().await?;
        if let Some(oid) = range.cast_oid {
            if identities.contains_key(&oid)
                || uqa_sql::catalog::casts::CastKey::new(range.oid, range.multirange.oid)
                    .is_some_and(|key| casts.contains_key(&key))
            {
                return Err(SQLError::Internal(format!(
                    "stored cast conflicts with range cast {oid}"
                )));
            }
        }
    }
    for _ in identities.into_entries() {
        control.check()?;
        work.checkpoint().await?;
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
    check_cast_identities(catalog, &control, memory, work).await?;
    let mut functions = BudgetedMap::new(memory);
    for (_, row) in d.casts.durable_entries() {
        control.check()?;
        work.checkpoint().await?;
        if let Some(oid) = row.conversion.function_oid() {
            functions.insert(oid.get(), None)?;
        }
    }
    for (_, row) in d.transforms.durable_entries() {
        control.check()?;
        work.checkpoint().await?;
        let (from, to) = row.routines.oids();
        for procedure in [from, to].into_iter().filter(|&id| id != 0) {
            functions.insert(procedure, None)?;
        }
    }
    super::operator_links::collect(catalog, &mut functions, &control, work).await?;
    super::index_support::collect(catalog, &mut functions, &control, work).await?;
    super::routine_links::bind(&d.sql_user_functions, &mut functions, &control, work).await?;
    super::operator_links::validate(catalog, &functions, &control, work).await?;
    super::index_support::validate(catalog, &functions, &control, work).await?;
    for (&key, row) in d.casts.durable_entries() {
        control.check()?;
        work.checkpoint().await?;
        let Some(oid) = row.conversion.function_oid() else {
            continue;
        };
        let target = super::routine_links::target(&functions, oid.get()).ok_or_else(|| {
            SQLError::Internal(format!(
                "stored cast {} references missing procedure {oid}",
                row.oid
            ))
        })?;
        if target
            .cast_conversion(catalog, key, oid.get(), &control, work)
            .await?
            != row.conversion
        {
            return Err(SQLError::Internal(format!(
                "stored cast {} has a different procedure signature",
                row.oid
            )));
        }
    }
    for (key, row) in d.transforms.durable_entries() {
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
            let target = super::routine_links::target(&functions, oid).ok_or_else(|| {
                SQLError::Internal(format!(
                    "stored transform {} references missing support function {oid}",
                    row.oid
                ))
            })?;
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
