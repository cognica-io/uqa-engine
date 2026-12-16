//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Verify ownership, namespaces, ordered prerequisite identities and unique
//! membership against the same catalog generation before publishing a restore.
use crate::catalog::{namespaces::schema_oid, selection_work::inline, CatalogReadView};
use uqa_core::{
    memory::{BudgetedMap, MemoryBudget},
    CancellationToken,
};
use uqa_sql::{
    catalog::{
        dependencies::{ObjectAddress, EXTENSION_CLASS, NAMESPACE_CLASS},
        security::authority::AuthorityCatalog,
        CatalogWork,
    },
    SQLError,
};

pub fn validate(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<(), SQLError> {
    inline(with_work(catalog, memory, cancellation, &mut ()))
}

fn invalid(kind: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX001".into(),
        message: format!("invalid restored extension {kind}"),
    }
}

pub(super) async fn with_work(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let definitions = &catalog.snapshot().definitions;
    let installed = &definitions.installed_extensions;
    if installed.is_empty() {
        return Ok(());
    }
    let owners =
        AuthorityCatalog::new_with_work(&definitions.roles, memory, cancellation, work).await?;
    let mut identities = BudgetedMap::new(memory);
    let mut members = BudgetedMap::new(memory);
    let mut namespaces = BudgetedMap::new(memory);
    let mut configurations = BudgetedMap::new(memory);
    for (builtin, _) in definitions.packages.bootstrap() {
        identities.insert(builtin.oid, ())?;
        for member in builtin.members {
            members.insert(*member, ())?;
        }
    }
    for (name, row) in installed.durable_entries() {
        owners.checkpoint(work).await?;
        owners.role(row.owner)?;
        if identities.insert(row.oid.get(), ())?.is_some() {
            return Err(invalid("object identity"));
        }
        namespaces.insert(row.namespace, false)?;
        let registered = definitions
            .packages
            .resolve_installation(name, row)
            .map_err(|_| invalid("package contract"))?;
        let release = registered
            .available_versions()
            .find(|release| release.version == row.version)
            .ok_or_else(|| invalid("installed version"))?;
        if row.prerequisites.len() != release.control.requires.len() {
            return Err(invalid("prerequisite count"));
        }
        for (dependency, oid) in release.control.requires.iter().zip(&row.prerequisites) {
            owners.checkpoint(work).await?;
            let expected = installed
                .get(dependency)
                .map(|other| other.oid.get())
                .or_else(|| {
                    definitions
                        .packages
                        .get(dependency)
                        .and_then(|p| p.bootstrap())
                        .map(|b| b.oid)
                });
            if expected != Some(oid.get()) {
                return Err(invalid("prerequisite identity"));
            }
        }
        for &member in &row.members {
            owners.checkpoint(work).await?;
            if member.class_id == EXTENSION_CLASS
                || member == ObjectAddress::whole(NAMESPACE_CLASS, row.namespace.get())
                || members.insert(member, ())?.is_some()
            {
                return Err(invalid("membership"));
            }
        }
        for config in &row.configuration {
            owners.checkpoint(work).await?;
            if configurations
                .insert((row.oid, config.relation), ())?
                .is_some()
            {
                return Err(invalid("configuration"));
            }
        }
    }
    for schema in definitions.schemas.keys() {
        owners.checkpoint(work).await?;
        if let Some(present) = namespaces.get_mut(&schema_oid(catalog, schema)?) {
            if *present {
                return Err(invalid("ambiguous schema"));
            }
            *present = true;
        }
    }
    for (_, present) in namespaces.iter() {
        owners.checkpoint(work).await?;
        if !present {
            return Err(invalid("schema"));
        }
    }
    owners.retire(work).await?;
    Ok(())
}
