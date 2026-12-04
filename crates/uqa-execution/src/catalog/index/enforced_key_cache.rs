//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The enforced keys of the tables a session writes, kept while the definitions they were read from are the same objects.

use uqa_core::memory::RetainedValue;

use parking_lot::Mutex;
use uqa_sql::{
    ast::{ColumnDef, TableKeyConstraint},
    catalog::{index::EnforcedKey, table_definition::SharedTableDefinition},
};
use uqa_storage::StorageBackendResult;

type IndexRows = crate::catalog::index::registry::CatalogIndexes;

/// Tables whose keys are kept. A statement writes its target and the tables its referential actions reach.
const TABLES: usize = 8;

struct Entry {
    table: String,
    constraints: Vec<TableKeyConstraint>,
    columns: Option<SharedTableDefinition<Vec<ColumnDef>>>,
    indexes: RetainedValue<IndexRows>,
    keys: Vec<EnforcedKey>,
}

/// A constraint inherits the collation of each indexed column unless the index overrides it. Retain its bound keys for the same column generation, constraints and index registry. Partition index ancestry depends on other tables and is resolved for each lookup.
#[derive(Default)]
pub struct EnforcedKeyCache {
    entries: Mutex<Vec<Entry>>,
}

impl EnforcedKeyCache {
    /// For callers whose key descriptors depend only on constraints and index rows.
    pub fn keys(
        &self,
        table: &str,
        constraints: Vec<TableKeyConstraint>,
        indexes: &RetainedValue<IndexRows>,
        find: impl FnOnce(Vec<TableKeyConstraint>) -> StorageBackendResult<Vec<EnforcedKey>>,
    ) -> StorageBackendResult<Vec<EnforcedKey>> {
        self.lookup(table, constraints, None, indexes, find)
    }

    pub fn keys_for_columns(
        &self,
        table: &str,
        constraints: Vec<TableKeyConstraint>,
        columns: &SharedTableDefinition<Vec<ColumnDef>>,
        indexes: &RetainedValue<IndexRows>,
        find: impl FnOnce(Vec<TableKeyConstraint>) -> StorageBackendResult<Vec<EnforcedKey>>,
    ) -> StorageBackendResult<Vec<EnforcedKey>> {
        self.lookup(table, constraints, Some(columns), indexes, find)
    }

    fn lookup(
        &self,
        table: &str,
        constraints: Vec<TableKeyConstraint>,
        columns: Option<&SharedTableDefinition<Vec<ColumnDef>>>,
        indexes: &RetainedValue<IndexRows>,
        find: impl FnOnce(Vec<TableKeyConstraint>) -> StorageBackendResult<Vec<EnforcedKey>>,
    ) -> StorageBackendResult<Vec<EnforcedKey>> {
        if let Some(entry) = self.entries.lock().iter().find(|entry| {
            entry.table == table
                && RetainedValue::ptr_eq(&entry.indexes, indexes)
                && match (&entry.columns, columns) {
                    (None, None) => true,
                    (Some(retained), Some(current)) => retained.shares_definition(current),
                    _ => false,
                }
                && entry.constraints == constraints
        }) {
            return Ok(entry.keys.clone());
        }
        let keys = find(constraints.clone())?;
        if keys.iter().all(|key| key.index_ancestors.is_empty()) {
            let mut entries = self.entries.lock();
            entries.retain(|entry| entry.table != table);
            if entries.len() == TABLES {
                entries.remove(0);
            }
            entries.push(Entry {
                table: table.to_owned(),
                constraints,
                columns: columns.cloned(),
                indexes: RetainedValue::clone(indexes),
                keys: keys.clone(),
            });
        }
        Ok(keys)
    }
}

#[cfg(test)]
mod tests;
