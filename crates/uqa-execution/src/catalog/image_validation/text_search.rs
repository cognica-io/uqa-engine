//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Check the namespace, owner and ordered dictionary references before publishing restored configurations.

use crate::catalog::{
    namespaces::{namespace_schema_exists_with_work, NamespaceWork},
    selection_work, CatalogReadView,
};
use uqa_core::{
    memory::{BudgetedMap, MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::{
        temporary_namespace::is_temporary_schema_name, text_search::CONFIGURATIONS, CatalogWork,
    },
    SQLError,
};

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
        message: format!("invalid restored text search configuration {field}"),
    }
}

pub(super) async fn with_work(
    catalog: &CatalogReadView,
    memory: &MemoryBudget,
    control: &ProductionControl<'_>,
    work: &mut (impl CatalogWork + NamespaceWork),
) -> Result<(), SQLError> {
    let definitions = &catalog.snapshot().definitions;
    let configs = &definitions.text_search_configurations;
    if configs.is_empty() {
        return Ok(());
    }
    let mut roles = BudgetedMap::new(memory);
    for role in definitions.roles.values() {
        selection_work::checkpoint(control, work).await?;
        roles.insert(role.identity(), ())?;
    }
    let mut names = BudgetedMap::new(memory);
    for cfg in configs.configurations() {
        selection_work::checkpoint(control, work).await?;
        if is_temporary_schema_name(cfg.schema) {
            continue;
        }
        if names.insert((cfg.schema, cfg.name), ())?.is_some() {
            return Err(invalid("name"));
        }
        if !configs.contains_key(&cfg.oid) {
            continue;
        }
        if !namespace_schema_exists_with_work(catalog, "", cfg.schema, control, work).await? {
            return Err(invalid("namespace"));
        }
        if roles.get(&cfg.owner).is_none() {
            return Err(invalid("owner"));
        }
        for (_, _, dict) in cfg.mappings() {
            selection_work::checkpoint(control, work).await?;
            if !CONFIGURATIONS
                .iter()
                .any(|seed| seed.dictionary.oid == dict)
            {
                return Err(invalid("dictionary"));
            }
        }
    }
    Ok(())
}
