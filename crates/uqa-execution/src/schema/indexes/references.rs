//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish metadata changes without rebuilding or removing the indexes that keep their catalog identities.

use super::registry::{IndexPublicationKind, IndexRegistryPublication};
use crate::catalog::index::{index_definition, index_references_column, registry::CatalogIndexes};
use uqa_sql::ast::IndexKey;
use uqa_storage::{CatalogIndexRow, StorageBackendError, StorageBackendResult};

pub(super) fn table_rename(
    row: &CatalogIndexRow,
    from: &uqa_core::RelationIdentity,
    to: &uqa_core::RelationIdentity,
) -> StorageBackendResult<CatalogIndexRow> {
    let mut keys = IndexKey::read_stored_uncontrolled(&row.columns_json)
        .map_err(|error| StorageBackendError::backend("index key references", error))?;
    let mut definition = index_definition(row)?;
    uqa_sql::catalog::index::stored::rename_relation_references(
        &mut keys,
        &mut definition,
        from,
        &to.qualified_name(),
    )
    .map_err(StorageBackendError::Other)?;
    let mut renamed = row.clone();
    renamed.table_name = to.qualified_name();
    renamed.relation.schema.clone_from(&to.schema);
    if keys
        .iter()
        .any(|key| matches!(key, IndexKey::Expression(_)))
    {
        renamed.columns_json = serde_json::to_string(&keys)?;
    }
    if definition.predicate.is_some() {
        renamed.definition_json = Some(serde_json::to_string(&definition)?);
    }
    Ok(renamed)
}

pub struct PreparedIndexMetadata {
    rows: CatalogIndexes,
    updates: Vec<CatalogIndexRow>,
}

pub fn column_rename(
    rows: &CatalogIndexes,
    table: &str,
    from: &str,
    to: &str,
) -> StorageBackendResult<PreparedIndexMetadata> {
    let mut updates = Vec::new();
    for row in rows.values() {
        if row.table_name != table || !index_references_column(row, from)? {
            continue;
        }
        let mut keys = IndexKey::read_stored_uncontrolled(&row.columns_json)
            .map_err(|error| StorageBackendError::backend("index key references", error))?;
        let mut definition = index_definition(row)?;
        uqa_sql::catalog::index::stored::rename_column_references(
            &mut keys,
            &mut definition,
            from,
            to,
        )
        .map_err(StorageBackendError::Other)?;
        let mut renamed = row.clone();
        renamed.columns_json = serde_json::to_string(&keys)?;
        renamed.definition_json = Some(serde_json::to_string(&definition)?);
        updates.push(renamed);
    }
    PreparedIndexMetadata::from_updates(rows, updates)
}

impl PreparedIndexMetadata {
    pub(crate) fn from_updates(
        rows: &CatalogIndexes,
        updates: Vec<CatalogIndexRow>,
    ) -> StorageBackendResult<Self> {
        let mut candidate = rows.clone();
        for row in &updates {
            candidate.replace(row.clone())?;
        }
        Ok(Self {
            rows: candidate,
            updates,
        })
    }

    pub fn publish(self, publication: &dyn IndexRegistryPublication) -> StorageBackendResult<()> {
        if self.updates.is_empty() {
            return Ok(());
        }
        for row in self.updates {
            publication.persist_index(&row, IndexPublicationKind::Metadata)?;
        }
        publication.publish_indexes(self.rows);
        Ok(())
    }
}

#[cfg(test)]
mod tests;
