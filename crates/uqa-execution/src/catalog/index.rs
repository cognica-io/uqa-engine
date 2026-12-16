//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

pub use uqa_sql::catalog::index::IndexDefinition;
use uqa_storage::{CatalogIndexRow, StorageBackendError, StorageBackendResult};

pub fn index_definition(index: &CatalogIndexRow) -> StorageBackendResult<IndexDefinition> {
    uqa_sql::catalog::index::stored::index_definition(index.definition_json.as_deref())
        .map_err(|error| StorageBackendError::backend("index definition", error))
}

/// The index-to-constraint edge identifies the declared key even after a rename or a concurrent swap.
pub(crate) fn owning_key<'a>(
    table: &'a super::CatalogTableSnapshot,
    index: &CatalogIndexRow,
    definition: &IndexDefinition,
) -> Result<Option<&'a uqa_sql::ast::TableKeyConstraint>, uqa_sql::SQLError> {
    let Some(owner) = definition.relationships.owning_constraint else {
        return Ok(None);
    };
    table
        .keys
        .iter()
        .find(|key| key.catalog_identity.is_some_and(|id| id.object_id == owner))
        .map(Some)
        .ok_or_else(|| {
            uqa_sql::SQLError::Internal(format!(
                "index `{}` has no owning constraint",
                index.relation.qualified_name()
            ))
        })
}

pub fn index_references_column(
    index: &CatalogIndexRow,
    column: &str,
) -> StorageBackendResult<bool> {
    uqa_sql::catalog::index::stored::references_column(
        &index.columns_json,
        index.definition_json.as_deref(),
        column,
    )
    .map_err(|error| StorageBackendError::backend("index references", error))
}

mod enforced_key_cache;
mod enforcement;
pub(crate) mod ordered;
pub use enforced_key_cache::EnforcedKeyCache;
pub use enforcement::{enforced_keys, enforced_keys_for_columns};
pub mod diskann;
pub mod physical;
pub mod registry;
pub mod value;
pub mod vectors;
