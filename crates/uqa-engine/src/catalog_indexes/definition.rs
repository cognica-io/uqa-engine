//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored index semantics and the common key-enforcement boundary.

use crate::{Engine, StorageBackendError, StorageBackendResult};
use uqa_sql::ast::TableKeyConstraint;

pub(crate) use uqa_sql::catalog::index::IndexDefinition;

pub(crate) use uqa_execution::catalog::index::index_definition;

impl Engine {
    /// Key descriptors used by row validation, key reservations, and conflict arbitration. Standalone unique indexes remain independent catalog objects and do not create SQL constraints.
    pub(crate) fn enforced_keys(&self, table: &str) -> StorageBackendResult<Vec<EnforcedKey>> {
        let (table, state) = self
            .try_table_with_name(table)?
            .ok_or_else(|| StorageBackendError::Other(format!("table `{table}` does not exist")))?;
        let columns = state.columns.snapshot();
        let constraints = state.declared_key_constraints(&columns);
        // The index rows the catalog view of this statement holds.
        let indexes = match self.query_catalog_snapshot.as_ref() {
            Some(snapshot) => snapshot.catalog_indexes.clone(),
            None => self.durable.catalog_indexes.snapshot(),
        };
        self.runtime.enforced_key_cache.keys_for_columns(
            &table,
            constraints,
            &columns,
            &indexes,
            |constraints| {
                uqa_execution::catalog::index::enforced_keys_for_columns(
                    &self.catalog_read_view(),
                    &table,
                    constraints,
                    &columns,
                )
            },
        )
    }
}

pub(crate) use uqa_sql::catalog::index::EnforcedKey;

impl Engine {
    pub(crate) fn referenceable_keys(
        &self,
        table: &str,
    ) -> StorageBackendResult<Vec<TableKeyConstraint>> {
        Ok(uqa_sql::catalog::index::referenceable_keys(
            self.enforced_keys(table)?,
        ))
    }
}
