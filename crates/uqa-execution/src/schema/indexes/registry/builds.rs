//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Select newly allocated physical indexes and preserve their catalog/build ordering.

use super::{
    index_definition, BTreeSet, CatalogIndexRow, IndexRegistryContext, StorageBackendError,
    StorageBackendResult,
};

use uqa_sql::{
    catalog::access_methods::{stored_index_method, DISKANN, GIST, HNSW, IVF},
    schema::indexes::options::IndexBuilder,
};

#[cfg(test)]
std::thread_local! {
    pub(super) static PHYSICAL_BUILD_SELECTIONS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

pub(in crate::schema::indexes) fn new_physical_indexes(
    previous: &crate::catalog::index::registry::CatalogIndexes,
    rows: &crate::catalog::index::registry::CatalogIndexes,
) -> StorageBackendResult<Vec<CatalogIndexRow>> {
    #[cfg(test)]
    PHYSICAL_BUILD_SELECTIONS.set(PHYSICAL_BUILD_SELECTIONS.get() + 1);
    let identities = previous
        .values()
        .map(|row| {
            Ok(index_definition(row)?
                .catalog
                .map(|identity| identity.identity.object_id))
        })
        .collect::<StorageBackendResult<BTreeSet<_>>>()?;
    let mut builds = Vec::new();
    for row in rows.values() {
        let definition = index_definition(row)?;
        if definition.state.ready()
            && (definition.relationships.parent_index.is_some()
                || stored_index_method(&row.index_type) == Some(&DISKANN))
            && !identities.contains(
                &definition
                    .catalog
                    .map(|identity| identity.identity.object_id),
            )
        {
            builds.push(row.clone());
        }
    }
    Ok(builds)
}

pub(crate) fn build(
    context: &IndexRegistryContext<'_>,
    row: &CatalogIndexRow,
) -> StorageBackendResult<()> {
    if let Some(build) = PreparedBuild::select(row)? {
        build.run(
            context,
            context.command.and_then(|command| command.progress),
        )?;
    }
    Ok(())
}

/// A physical build is selected from a single stored declaration. Both initial partition publication and replacement use its resolved method.
pub(crate) struct PreparedBuild<'a> {
    row: &'a CatalogIndexRow,
    pub(crate) statement: uqa_sql::ast::CreateIndex,
    pub(crate) builder: IndexBuilder,
}

impl<'a> PreparedBuild<'a> {
    pub(crate) fn select(row: &'a CatalogIndexRow) -> StorageBackendResult<Option<Self>> {
        let method = stored_index_method(&row.index_type).ok_or_else(|| {
            StorageBackendError::Other(format!("unknown stored access method {}", row.index_type))
        })?;
        if *method == GIST {
            // WITHOUT OVERLAPS is enforced by the constraint, without an auxiliary stored search tree.
            return Ok(None);
        }
        let statement = uqa_sql::catalog::index::stored::declaration(row)
            .map_err(|error| StorageBackendError::backend("stored index declaration", error))?;
        let builder = IndexBuilder::for_method(*method)
            .map_err(|error| StorageBackendError::backend("stored index method", error))?;
        Ok(Some(Self {
            row,
            statement,
            builder,
        }))
    }

    pub(crate) fn run(
        &self,
        context: &IndexRegistryContext<'_>,
        progress: Option<&dyn crate::schema::indexes::progress::IndexBuildProgress>,
    ) -> StorageBackendResult<()> {
        if self.builder == IndexBuilder::DiskANN {
            return super::super::diskann::build(context.vectors, context.builds, self.row);
        }
        super::super::creation::build_physical_index(
            context.vectors,
            context.builds,
            &self.statement,
            self.builder,
            progress,
        )
        .map_err(|error| StorageBackendError::backend("physical index build", error))
    }
}

/// A name or identity reservation can refresh the catalog between a physical build and its registry publication. Only the completed registry can select the live writer's final binding.
pub(super) fn rebind(
    context: &IndexRegistryContext<'_>,
    row: &CatalogIndexRow,
) -> StorageBackendResult<()> {
    let Some(method) =
        stored_index_method(&row.index_type).filter(|method| matches!(**method, IVF | HNSW))
    else {
        return Ok(());
    };
    let statement = uqa_sql::catalog::index::stored::declaration(row)
        .map_err(|error| StorageBackendError::backend("partition index declaration", error))?;
    let target = uqa_sql::schema::indexes::vectors::resolve_vector_index_columns(
        context.vectors,
        &statement,
        method.name,
    )
    .map_err(|error| StorageBackendError::backend("bind published vector index", error))?;
    for (field, dimensions) in target.fields {
        let spec = crate::catalog::index::vectors::stored_spec(row, dimensions)?;
        context.publication.rebind_persistent_vector_field(
            &target.table,
            field,
            dimensions,
            spec,
        )?;
    }
    Ok(())
}
