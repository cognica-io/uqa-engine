//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::PartitionCatalog;
use crate::SQLError;
use std::collections::BTreeSet;
pub fn partition_hierarchy_root(
    catalog: &dyn PartitionCatalog,
    table: &str,
) -> Result<Option<String>, SQLError> {
    let current = catalog
        .try_resolve_table_name(table)
        .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
    let mut participates = false;
    let chain = partition_lineage(current, |table| {
        let hierarchy = catalog
            .try_table_hierarchy(table)
            .map_err(|error| SQLError::Internal(format!("read partition hierarchy: {error}")))?;
        participates |= hierarchy.partition_spec.is_some() || hierarchy.is_partition();
        partition_parent(&hierarchy)
    })?;
    Ok(if participates {
        chain.into_iter().last()
    } else {
        None
    })
}

fn resolve_table(catalog: &dyn PartitionCatalog, table: &str) -> Result<String, SQLError> {
    catalog
        .try_resolve_table_name(table)
        .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))
}

/// The relation followed by each partitioned table it is a partition of, nearest first. A foreign key that references a table which is not partitioned reads `ONLY` that table, as `PostgreSQL`'s referential queries do, so plain inheritance parents are not among them.
pub fn partition_ancestor_tables(
    catalog: &dyn PartitionCatalog,
    table: &str,
) -> Result<Vec<String>, SQLError> {
    partition_lineage(resolve_table(catalog, table)?, |current| {
        let hierarchy = catalog
            .try_table_hierarchy(current)
            .map_err(|error| SQLError::Internal(format!("read partition hierarchy: {error}")))?;
        partition_parent(&hierarchy)
    })
}

/// Select only the declarative partition parent. Ordinary inheritance has independent membership.
pub fn partition_parent(
    hierarchy: &crate::ast::TableHierarchy,
) -> Result<Option<String>, SQLError> {
    Ok(parent_bound(hierarchy)?.map(|(parent, _)| parent.to_owned()))
}

/// Borrow the immediate parent and its bound together, excluding ordinary inheritance.
pub fn parent_bound(
    hierarchy: &crate::ast::TableHierarchy,
) -> Result<Option<(&str, &crate::ast::PartitionBound)>, SQLError> {
    let Some(bound) = &hierarchy.partition_bound else {
        return Ok(None);
    };
    hierarchy
        .parents
        .first()
        .map(|parent| Some((parent.as_str(), bound)))
        .ok_or_else(|| SQLError::Internal("partition has no parent relation".into()))
}

/// Read a partition chain from a single catalog generation.
pub fn partition_lineage(
    mut current: String,
    mut parent: impl FnMut(&str) -> Result<Option<String>, SQLError>,
) -> Result<Vec<String>, SQLError> {
    let mut output = Vec::new();
    let mut visited = BTreeSet::new();
    loop {
        if !visited.insert(current.clone()) {
            return Err(SQLError::Internal(format!(
                "partition hierarchy cycle reaches `{current}`"
            )));
        }
        let next = parent(&current)?;
        output.push(current);
        let Some(next) = next else { return Ok(output) };
        current = next;
    }
}

/// The relations whose rows a foreign key reads for `table`: the table and, when it is partitioned, every partition below it, each before its own partitions. The rows of a plain inheritance child belong to the child alone, as `PostgreSQL`'s referential queries read `ONLY` a table that is not partitioned.
pub fn foreign_key_scan_tables(
    catalog: &dyn PartitionCatalog,
    table: &str,
) -> Result<Vec<String>, SQLError> {
    let mut pending = vec![resolve_table(catalog, table)?];
    let mut output = Vec::new();
    let mut visited = BTreeSet::new();
    while let Some(current) = pending.pop() {
        if !visited.insert(current.clone()) {
            return Err(SQLError::Internal(format!(
                "partition hierarchy cycle reaches `{current}`"
            )));
        }
        let hierarchy = catalog
            .try_table_hierarchy(&current)
            .map_err(|error| SQLError::Internal(format!("read partition hierarchy: {error}")))?;
        if hierarchy.partition_spec.is_some() {
            let mut partitions = catalog.direct_hierarchy_children(&current)?;
            partitions.reverse();
            pending.extend(partitions);
        }
        output.push(current);
    }
    Ok(output)
}

/// Return the physical counter owner for legacy auto-increment metadata. Declarative partitions share the top partitioned parent's counter; newly created SERIAL and identity columns use their durable sequence binding instead.
pub fn partition_identity_owner(
    catalog: &dyn PartitionCatalog,
    table: &str,
) -> Result<String, SQLError> {
    if let Some(root) = partition_hierarchy_root(catalog, table)? {
        return Ok(root);
    }
    catalog
        .try_resolve_table_name(table)
        .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        .ok_or_else(|| SQLError::UnknownTable(table.to_string()))
}

#[cfg(test)]
mod tests;
