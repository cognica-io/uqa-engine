//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::named_owners::NamedOwners;
use crate::catalog::{namespaces::NamespaceWork, selection_work, CatalogReadView};
use uqa_core::{
    memory::{BudgetedMap, MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{catalog::temporary_namespace::is_temporary_schema_name, SQLError};

pub fn validate(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<(), SQLError> {
    let control = ProductionControl::new(memory, cancellation, cancellation);
    selection_work::inline(with_work(catalog, memory, &control, &mut ()))
}

fn invalid(field: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX001".into(),
        message: format!("invalid restored statistics object {field}"),
    }
}

pub(super) async fn with_work(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    control: &ProductionControl<'_>,
    work: &mut impl NamespaceWork,
) -> Result<(), SQLError> {
    let snapshot = catalog.snapshot();
    let objects = &snapshot.definitions.statistics_objects;
    if objects.durable_entries().next().is_none() {
        return Ok(());
    }
    let mut owners = NamedOwners::new(catalog, memory, control, work, invalid).await?;
    let mut referenced = BudgetedMap::new(memory);
    let mut oids = BudgetedMap::new(memory);
    for (name, object) in objects.durable_entries() {
        selection_work::checkpoint(control, work).await?;
        if object.temporary || is_temporary_schema_name(&name.schema) {
            return Err(invalid("persistence"));
        }
        owners.name(&name.schema, &name.name)?;
        owners
            .check_binding(catalog, &name.schema, object.owner, control, work)
            .await?;
        if oids.insert(object.oid, ())?.is_some() {
            return Err(invalid("OID"));
        }
        referenced.insert(object.table_oid, None)?;
    }
    for name in snapshot
        .tables
        .iter()
        .map(|(name, _)| name)
        .chain(
            snapshot
                .definitions
                .foreign_tables
                .iter()
                .map(|(name, _)| name),
        )
        .chain(snapshot.definitions.views.iter().map(|(name, _)| name))
    {
        selection_work::checkpoint(control, work).await?;
        let Some(source) = crate::catalog::statistics::Source::at(catalog, name) else {
            continue;
        };
        if let Some(slot) = referenced.get_mut(&source.oid()) {
            if source.temporary() || slot.replace(source).is_some() {
                return Err(invalid("relation"));
            }
        }
    }
    for (_, object) in objects.durable_entries() {
        selection_work::checkpoint(control, work).await?;
        let table = referenced
            .get(&object.table_oid)
            .copied()
            .flatten()
            .ok_or_else(|| invalid("relation"))?;
        object
            .keys
            .validate_columns(&table.columns()?, control)
            .map_err(|error| match error {
                SQLError::UnknownColumn(_) | SQLError::Unsupported(_) => invalid("attribute"),
                other => other,
            })?;
    }
    Ok(())
}
