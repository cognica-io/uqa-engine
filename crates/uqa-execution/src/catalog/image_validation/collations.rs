//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Validate restored changes against the installed and user-defined collation namespaces.

use super::named_owners::NamedOwners;
use crate::catalog::{namespaces::NamespaceWork, selection_work, CatalogReadView};
use uqa_core::{
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::{
        collations::{
            registry::{CollationChange, CollationDefinitions},
            system_collation_named,
        },
        temporary_namespace::is_temporary_schema_name,
    },
    SQLError,
};

pub fn validate(
    catalog: &CatalogReadView,
    definitions: &CollationDefinitions,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<(), SQLError> {
    let control = ProductionControl::new(memory, cancellation, cancellation);
    selection_work::inline(with_work(catalog, definitions, memory, &control, &mut ()))
}

fn invalid(field: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "XX001".into(),
        message: format!("invalid restored collation {field}"),
    }
}

pub(super) async fn with_work(
    catalog: &CatalogReadView,
    definitions: &CollationDefinitions,
    memory: &MemoryBudget,
    control: &ProductionControl<'_>,
    work: &mut impl NamespaceWork,
) -> Result<(), SQLError> {
    if definitions.is_empty() {
        return Ok(());
    }
    let mut owners = NamedOwners::new(catalog, memory, control, work, invalid).await?;
    for (_, change) in definitions {
        selection_work::checkpoint(control, work).await?;
        let CollationChange::Defined(entry) = change else {
            continue;
        };
        let name = &entry.identity.name;
        let schema = &entry.identity.schema;
        if is_temporary_schema_name(schema) {
            continue;
        }
        if schema == "pg_catalog"
            && system_collation_named(name)
                .is_some_and(|installed| !definitions.contains_key(&installed.oid))
        {
            return Err(invalid("name"));
        }
        owners.name(schema, name)?;
        owners
            .check_binding(catalog, schema, entry.owner, control, work)
            .await?;
    }
    Ok(())
}
