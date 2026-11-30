//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepare complete index names and bound row references before their owner moves, preserving physical keys and identities.

use super::registry::{IndexRegistryChange, IndexRegistryContext, IndexRegistryPublication};
use crate::row_locks::RelationLockMode;
use crate::schema::namespaces::relations::RelationCreationContext;
use crate::storage_errors::storage_error;
use uqa_core::RelationIdentity;
use uqa_sql::{
    schema::relation_alteration::{relocation::ensure_name_available, RelationAlterNames},
    SQLError,
};
use uqa_storage::CatalogIndexRow;

pub struct PreparedIndexRelocations {
    rows: Vec<(CatalogIndexRow, CatalogIndexRow)>,
}

impl PreparedIndexRelocations {
    /// Admit the complete native generation after all destination locks and refreshes, before the owning relation changes.
    pub fn prepare_publication(
        self,
        publication: &dyn IndexRegistryPublication,
    ) -> Result<super::registry::PreparedIndexNameChange, SQLError> {
        IndexRegistryChange::prepare_name_changes(publication, self.rows)
            .map_err(|error| storage_error("prepare index names", &error))
    }

    /// Every identity and destination lock was retained before the owning relation moved. Publication must not reload the partly moved catalog.
    pub fn publish(self, publication: &dyn IndexRegistryPublication) -> Result<(), SQLError> {
        self.prepare_publication(publication)?
            .publish(publication)
            .map_err(|error| storage_error("move index namespace", &error))
    }
}

#[cfg(test)]
mod tests;

pub fn prepare_table_indexes(
    context: &IndexRegistryContext<'_>,
    creation: &RelationCreationContext<'_>,
    names: &dyn RelationAlterNames,
    source: &RelationIdentity,
    target: &RelationIdentity,
) -> Result<PreparedIndexRelocations, SQLError> {
    let catalog = context.identities.catalog.current_catalog_snapshot();
    let from = source.qualified_name();
    let to = target.qualified_name();
    let mut identities = Vec::new();
    for row in catalog.catalog_indexes().filter(|row| {
        row.relation.schema == source.schema && (row.table_name == from || row.table_name == to)
    }) {
        let identity = crate::catalog::index::index_definition(row)
            .map_err(|error| storage_error("move index namespace", &error))?
            .catalog
            .ok_or_else(|| SQLError::Internal("moved index has no catalog identity".into()))?
            .identity;
        identities.push(identity);
    }
    identities.sort_unstable_by_key(|identity| identity.oid);
    let mut rows = Vec::new();
    for identity in identities {
        let Some(current) = super::registry::binding::index_identity(
            context,
            identity.object_id,
            RelationLockMode::AccessExclusive,
        )
        .map_err(|error| storage_error("move index namespace", &error))?
        else {
            continue;
        };
        let destination = RelationIdentity::new(&target.schema, &current.relation.name);
        if destination != current.relation {
            ensure_name_available(names, &destination)?;
            creation.reserve_name(&destination.qualified_name())?;
        }
        let renamed = super::references::table_rename(&current, source, target)
            .map_err(|error| storage_error("rename index row references", &error))?;
        rows.push((current, renamed));
    }
    Ok(PreparedIndexRelocations { rows })
}
