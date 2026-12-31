//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Prepare index registry changes before publishing their owning table definitions.

use crate::catalog::index::registry::CatalogIndexes;
use crate::catalog::{identity::CatalogIdentityReservationContext, index::index_definition};
use std::collections::{BTreeMap, BTreeSet};
use uqa_core::memory::RetainedValue;
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{ColumnDef, IndexKey, TableConstraintSet},
    catalog::{
        access_methods::{stored_index_method, DISKANN},
        index::{IndexCatalogIdentity, IndexDefinition},
    },
    schema::constraint_metadata::{CatalogObjectAllocator, CatalogOidClass},
};
use uqa_storage::{CatalogIndexRow, StorageBackendError, StorageBackendResult};

pub mod binding;
pub(crate) mod builds;
pub(super) mod constraints;
pub(crate) mod foreign_keys;
pub mod lifecycle;
mod names;
mod owners;
pub(super) mod partitions;
mod recheck;
pub(super) mod rotation;
pub(super) mod schema;
pub mod statistics;
pub(crate) mod validation;

/// Names and the clustering preference preserve analyzed SQL identities. Definition changes invalidate the indexed relation's analysis.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexPublicationKind {
    Definition,
    Metadata,
}

pub trait IndexRegistryPublication: statistics::IndexStatisticsPublication {
    fn index_catalog(&self) -> RetainedValue<CatalogIndexes>;
    fn index_table_persistence(
        &self,
        table: &str,
    ) -> StorageBackendResult<uqa_sql::ast::RelationPersistence>;
    fn persist_index(
        &self,
        row: &CatalogIndexRow,
        kind: IndexPublicationKind,
    ) -> StorageBackendResult<()>;
    fn erase_index(
        &self,
        row: &CatalogIndexRow,
        kind: IndexPublicationKind,
    ) -> StorageBackendResult<()>;
    fn publish_indexes(&self, indexes: CatalogIndexes);
    fn publish_index_measurements(&self, indexes: &[BuiltIndex<'_>]) -> StorageBackendResult<()>;
    fn refresh_index_table(&self, table: &str) -> StorageBackendResult<()>;
    fn rebuild_index(
        &self,
        index: &CatalogIndexRow,
        binding: &IndexCatalogIdentity,
        command: super::creation::IndexBuildCommand<'_>,
    ) -> StorageBackendResult<()>;
    fn refresh_index_build(
        &self,
        index: &CatalogIndexRow,
        binding: &IndexCatalogIdentity,
        command: super::creation::IndexBuildCommand<'_>,
    ) -> StorageBackendResult<()>;
    /// Attach the completed persistent build after all catalog reservations and publications. Memory and temporary handles retain their original contents.
    fn rebind_persistent_vector_field(
        &self,
        table: &str,
        field: &str,
        dimensions: u32,
        spec: uqa_storage::VectorIndexSpec,
    ) -> StorageBackendResult<()>;
    /// Replace a name-bound live handle while retaining its stored generation and canonical data.
    fn rebind_diskann_index(&self, row: &CatalogIndexRow) -> StorageBackendResult<()>;
}

#[derive(Clone, Copy)]
pub struct IndexRegistryContext<'a> {
    pub hierarchy: &'a dyn super::IndexBuildCatalog,
    pub command: Option<super::creation::IndexBuildCommand<'a>>,
    pub identities: CatalogIdentityReservationContext<'a>,
    pub constraint_catalog:
        &'a dyn crate::schema::constraints::names::catalog::ConstraintNameCatalog,
    pub publication: &'a dyn IndexRegistryPublication,
    pub builds: &'a dyn super::creation::IndexCreationPublication,
    pub retirement: &'a dyn super::removal::IndexRemovalPublication,
    pub vectors: &'a dyn uqa_sql::schema::indexes::vectors::VectorIndexCatalog,
    pub tables: &'a dyn crate::schema::publication::TableSchemaCatalog,
    pub locks: &'a dyn crate::row_locks::binding::RelationLockSession,
    pub lock_catalog: &'a dyn crate::row_locks::binding::RelationLockCatalog,
}

impl IndexRegistryContext<'_> {
    fn refresh(&self, table: &str, row: Option<&CatalogIndexRow>) -> StorageBackendResult<()> {
        if let Some((row, command)) = row.zip(self.command) {
            let binding = index_definition(row)?
                .catalog
                .ok_or_else(|| invalid("built index has no identity"))?;
            self.publication.refresh_index_build(row, &binding, command)
        } else {
            self.publication.refresh_index_table(table)
        }
    }

    pub fn name_constraint_indexes(
        &self,
        table: &str,
        keys: &mut [uqa_sql::ast::TableKeyConstraint],
    ) -> StorageBackendResult<()> {
        let catalog = self.identities.catalog.current_catalog_snapshot();
        uqa_sql::schema::indexes::names::name_constraint_indexes(
            &partitions::CandidateNames {
                catalog: &catalog,
                snapshot: catalog.snapshot(),
                rows: &catalog.snapshot().definitions.catalog_indexes,
            },
            table,
            keys,
        )
        .map_err(|error| StorageBackendError::backend("constraint index names", error))
    }
}

/// The table and catalog identity selected by a ready index definition.
pub struct BuiltIndex<'a> {
    pub table: &'a str,
    pub object_id: [u8; 16],
}

#[derive(Default)]
pub struct IndexRegistryChange {
    pub upserts: Vec<CatalogIndexRow>,
    pub removals: Vec<CatalogIndexRow>,
    schema: Vec<schema::OwnerChange>,
    physical_builds: Vec<CatalogIndexRow>,
}

impl IndexRegistryChange {
    /// A name change preserves every physical key and must not hydrate the indexed table.
    pub(super) fn rename(
        context: &IndexRegistryContext<'_>,
        previous: &CatalogIndexRow,
        renamed: CatalogIndexRow,
    ) -> StorageBackendResult<()> {
        Self::prepare_name_changes(context.publication, vec![(previous.clone(), renamed)])?
            .publish(context.publication)
    }

    pub(super) fn prepare_name_changes(
        publication: &dyn IndexRegistryPublication,
        changes: Vec<(CatalogIndexRow, CatalogIndexRow)>,
    ) -> StorageBackendResult<PreparedIndexNameChange> {
        let mut candidate = publication.index_catalog().as_ref().clone();
        for (previous, renamed) in &changes {
            candidate.rename(&previous.relation, renamed.clone())?;
        }
        Ok(PreparedIndexNameChange { candidate, changes })
    }

    /// All identity reservations and schema candidate writes precede this non-refreshing publication path. The caller's schema transaction restores both registries if persistence or physical hydration fails.
    pub fn publish(self, context: &IndexRegistryContext<'_>) -> StorageBackendResult<()> {
        self.publish_with_partitions(context, Vec::new(), None)
    }

    fn proposed_indexes(
        &self,
        publication: &dyn IndexRegistryPublication,
    ) -> StorageBackendResult<(CatalogIndexes, statistics::IndexLifetimes)> {
        let mut candidate = publication.index_catalog().as_ref().clone();
        let mut changes = statistics::IndexLifetimes::default();
        for row in &self.removals {
            changes.previous(row)?;
            candidate.remove(&row.relation)?;
        }
        for row in &self.upserts {
            if let Some(previous) = candidate.get(&row.relation) {
                changes.previous(previous)?;
            }
            candidate.insert(
                row.clone(),
                publication.index_table_persistence(&row.table_name)?,
            )?;
        }
        Ok((candidate, changes))
    }

    fn publish_with_partitions(
        mut self,
        context: &IndexRegistryContext<'_>,
        partitions: Vec<uqa_sql::semantics::partition::PartitionTreeNode>,
        root: Option<&RelationIdentity>,
    ) -> StorageBackendResult<()> {
        use super::progress::BuildEvent;
        let partition_count = i64::try_from(partitions.len()).map_err(invalid)?;
        if let Some(progress) = context.command.and_then(|command| command.progress) {
            progress.report(BuildEvent::Partitions {
                total: partition_count,
            });
        }
        let publication = context.publication;
        let (candidate, mut changes) = self.proposed_indexes(publication)?;
        let partition_builds = partitions::take_builds(
            partitions,
            &mut self.physical_builds,
            root.and_then(|relation| candidate.get(relation)),
        )?;
        let mut tables = BTreeSet::new();
        for row in self
            .physical_builds
            .iter()
            .filter(|row| stored_index_method(&row.index_type) != Some(&DISKANN))
        {
            builds::build(context, row)?;
        }
        for change in &self.schema {
            let state = change.current(context.tables)?;
            state.persist_candidate(&change.columns, &change.constraints)?;
            tables.insert(change.relation.qualified_name());
        }
        for row in &self.removals {
            publication.erase_index(row, IndexPublicationKind::Definition)?;
            tables.insert(row.table_name.clone());
        }
        for row in &self.upserts {
            publication.persist_index(row, IndexPublicationKind::Definition)?;
            let definition = index_definition(row)?;
            if let Some(owner) = definition.catalog {
                changes.selected(owner.identity)?;
            }
            if definition.state.ready() {
                tables.insert(row.table_name.clone());
            }
        }
        for row in self
            .physical_builds
            .iter()
            .filter(|row| stored_index_method(&row.index_type) == Some(&DISKANN))
        {
            builds::build(context, row)?;
        }
        for change in self.schema {
            let state = change.current(context.tables)?;
            state.publish_constraints(change.columns, change.constraints)?;
        }
        publication.publish_indexes(candidate);
        changes.publish(publication);
        // A partitioned index finishes after its own children. An attached index already owns its physical data.
        for step in partition_builds {
            let (table, index) = match step {
                partitions::PartitionBuild::Enter(table) => {
                    if let Some(command) = context.command {
                        command.check_partition(&table).map_err(|error| {
                            StorageBackendError::backend("partition index declaration", error)
                        })?;
                    }
                    continue;
                }
                partitions::PartitionBuild::Finish(table, index) => (table, index),
            };
            if let Some(index) = &index {
                builds::build(context, index)?;
            }
            if tables.remove(&table) {
                context.refresh(&table, index.as_ref())?;
            }
            if let Some(progress) = context.command.and_then(|command| command.progress) {
                progress.report(BuildEvent::PartitionDone);
            }
        }
        let root =
            root.and_then(|relation| self.upserts.iter().find(|row| &row.relation == relation));
        for table in tables {
            context.refresh(&table, root.filter(|row| row.table_name == table))?;
        }
        finish_builds(context, &self.upserts)
    }
}

/// Explicit and constraint indexes acquire their initial populations only
/// after all local keys and partition children have been installed.
fn finish_builds(
    context: &IndexRegistryContext<'_>,
    rows: &[CatalogIndexRow],
) -> StorageBackendResult<()> {
    let mut built = Vec::new();
    for row in rows {
        let definition = index_definition(row)?;
        if definition.state.ready() {
            builds::rebind(context, row)?;
            let binding = definition
                .catalog
                .ok_or_else(|| invalid("built index has no identity"))?;
            built.push(BuiltIndex {
                table: &row.table_name,
                object_id: binding.identity.object_id,
            });
        }
    }
    if !built.is_empty() {
        context.publication.publish_index_measurements(&built)?;
    }
    Ok(())
}

/// A fully admitted native index generation retained before its owning table changes.
pub struct PreparedIndexNameChange {
    candidate: CatalogIndexes,
    changes: Vec<(CatalogIndexRow, CatalogIndexRow)>,
}

impl PreparedIndexNameChange {
    /// Persist and install the retained generation without another native index allocation.
    pub fn publish(self, publication: &dyn IndexRegistryPublication) -> StorageBackendResult<()> {
        if self.changes.is_empty() {
            return Ok(());
        }
        for (previous, renamed) in &self.changes {
            if previous.relation != renamed.relation {
                publication.erase_index(previous, IndexPublicationKind::Metadata)?;
            }
            publication.persist_index(renamed, IndexPublicationKind::Metadata)?;
        }
        publication.publish_indexes(self.candidate);
        for (_, renamed) in &self.changes {
            if stored_index_method(&renamed.index_type) == Some(&DISKANN) {
                publication.rebind_diskann_index(renamed)?;
            }
        }
        Ok(())
    }
}

pub fn prepare_constraint_indexes(
    context: &IndexRegistryContext<'_>,
    table: &str,
    table_object_id: [u8; 16],
    columns: &mut [ColumnDef],
    constraints: &mut TableConstraintSet,
) -> StorageBackendResult<IndexRegistryChange> {
    let relation = RelationIdentity::from_legacy_name(table).map_err(invalid)?;
    let catalog = context.identities.catalog.current_catalog_snapshot();
    let previous = &catalog.snapshot().definitions.catalog_indexes;
    let mut allocator = context
        .identities
        .allocator(crate::catalog::identity::allocate_catalog_object_id);
    let mut candidate = catalog.snapshot().clone();
    schema::replace(&mut candidate, &relation, columns, constraints)?;
    let mut schema = schema::prepare_descendants(
        &catalog,
        &mut candidate,
        &relation,
        &mut allocator,
        |name| {
            let state = context
                .tables
                .table_state(&name.qualified_name())?
                .ok_or_else(|| invalid("partition disappeared"))?;
            Ok((state.columns(), state.constraints(), state.object_id()))
        },
    )?;
    // Descendant identity and name reservations may refresh independently renamed indexes.
    let catalog = recheck::validate(context, &catalog, &catalog, previous, &relation)?;
    let previous = &catalog.snapshot().definitions.catalog_indexes;
    let candidate =
        schema::refreshed_candidate(&catalog, &relation, columns, constraints, &mut schema)?;
    let mut rows = previous.as_ref().clone();
    for (name, columns, constraints) in std::iter::once((&relation, &*columns, &*constraints))
        .chain(schema.iter().map(|change| {
            (
                &change.relation,
                change.columns.as_slice(),
                &change.constraints,
            )
        }))
    {
        let change = constraints::prepare(
            &catalog,
            &name.qualified_name(),
            candidate.snapshot().tables[name].object_id,
            columns,
            constraints,
            &mut allocator,
        )?;
        for removed in change.removals {
            rows.remove(&removed.relation)?;
        }
        for row in change.upserts {
            rows.insert_in(row, candidate.snapshot())?;
        }
    }
    partitions::detach(&candidate, &mut rows)?;
    partitions::materialize(&candidate, &mut rows, &mut allocator)?;
    foreign_keys::bind(&rows, columns, constraints, true)?;
    for change in &mut schema {
        foreign_keys::bind(&rows, &mut change.columns, &mut change.constraints, true)?;
    }
    validation::validate(&candidate, &rows)?;
    let mut change = difference(previous, &rows)?;
    change.schema = schema;
    if catalog.snapshot().tables[&relation].object_id != table_object_id {
        return Err(invalid("index owner changed before preparation"));
    }
    names::reserve_new_names(context, previous, &rows)?;
    names::reserve_constraints(
        context,
        table_object_id,
        columns,
        constraints,
        &mut change.schema,
    )?;
    let current = recheck::validate(context, &catalog, &candidate, &rows, &relation)?;
    schema::refresh_names(&current, &relation, constraints, &mut change.schema)?;
    Ok(change)
}

struct IndexRegistryRows {
    upserts: Vec<CatalogIndexRow>,
    removals: Vec<CatalogIndexRow>,
}

fn changed_rows(
    previous: &crate::catalog::index::registry::CatalogIndexes,
    rows: &crate::catalog::index::registry::CatalogIndexes,
) -> IndexRegistryRows {
    IndexRegistryRows {
        upserts: rows
            .iter()
            .filter(|(name, row)| previous.get(*name).is_none_or(|old| !same_row(old, row)))
            .map(|(_, row)| row.clone())
            .collect(),
        removals: previous
            .iter()
            .filter(|(name, old)| {
                rows.get(*name)
                    .is_none_or(|row| row.table_name != old.table_name)
            })
            .map(|(_, row)| row.clone())
            .collect(),
    }
}

fn difference(
    previous: &crate::catalog::index::registry::CatalogIndexes,
    rows: &crate::catalog::index::registry::CatalogIndexes,
) -> StorageBackendResult<IndexRegistryChange> {
    let IndexRegistryRows { upserts, removals } = changed_rows(previous, rows);
    Ok(IndexRegistryChange {
        upserts,
        removals,
        schema: Vec::new(),
        physical_builds: builds::new_physical_indexes(previous, rows)?,
    })
}

fn same_row(left: &CatalogIndexRow, right: &CatalogIndexRow) -> bool {
    left.relation == right.relation
        && left.table_name == right.table_name
        && left.index_type == right.index_type
        && left.columns_json == right.columns_json
        && left.parameters_json == right.parameters_json
        && left.definition_json == right.definition_json
}

fn invalid(error: impl ToString) -> StorageBackendError {
    StorageBackendError::Other(error.to_string())
}

fn metadata_error(
    error: uqa_sql::schema::constraint_metadata::ConstraintMetadataError,
) -> StorageBackendError {
    StorageBackendError::backend("index registry", error)
}

/// Construct only partition indexes newly introduced by an initial catalog conversion. Existing stored physical indexes keep the strict restore path.
pub fn build_restored_partition_indexes(
    context: &IndexRegistryContext<'_>,
    rows: &[CatalogIndexRow],
) -> StorageBackendResult<()> {
    for row in rows {
        builds::build(context, row)?;
    }
    Ok(())
}
