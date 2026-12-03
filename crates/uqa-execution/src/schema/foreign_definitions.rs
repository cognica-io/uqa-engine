//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Persist foreign definition candidates before publishing their live catalog registries.
use crate::catalog::foreign::StoredForeignTable;
use crate::schema::{
    events::context::EventLifecycleContext,
    foreign_table_alteration::ForeignTableAlterPublication,
    publication::dependencies::CatalogPublicationChanges,
    view_references::{self, ViewReferenceContext},
};
use uqa_core::RelationIdentity;
use uqa_sql::schema::foreign_tables::dependencies as declarations;
use uqa_storage::{CatalogFacade, StorageBackendError, StorageBackendResult};
pub mod migration;
pub struct ForeignDefinitionContext<'a> {
    pub tuples: &'a dyn crate::catalog::identity::tuple_heap::RelationTupleAllocator,
    pub registry: &'a dyn ForeignRegistryReads,
    pub publication: &'a dyn ForeignTableAlterPublication,
    pub catalog: Option<&'a dyn CatalogFacade>,
    pub changes: &'a dyn CatalogPublicationChanges,
    pub views: ViewReferenceContext<'a>,
    pub events: EventLifecycleContext<'a>,
}
impl ForeignDefinitionContext<'_> {
    pub fn persist_foreign_table_definition(
        &self,
        relation: &RelationIdentity,
        table: &StoredForeignTable,
    ) -> StorageBackendResult<()> {
        let Some(catalog) = self.catalog else {
            return Ok(());
        };
        let security = self
            .registry
            .security()
            .get(relation)
            .cloned()
            .ok_or_else(|| {
                StorageBackendError::Other(format!(
                    "foreign table `{}` has no security metadata",
                    relation.qualified_name()
                ))
            })?;
        table.persist(Some(catalog), relation, &security)
    }

    fn update_foreign_table_definition(
        &self,
        table_name: &str,
        update: impl FnOnce(&mut StoredForeignTable) -> StorageBackendResult<bool>,
    ) -> StorageBackendResult<Option<bool>> {
        let relation =
            RelationIdentity::from_legacy_name(table_name).map_err(StorageBackendError::Other)?;
        let Some(mut table) = self.registry.tables().get(&relation).cloned() else {
            return Ok(None);
        };
        if !update(&mut table)? {
            return Ok(Some(false));
        }
        let mut next = self.publication.foreign_catalog();
        next.replace_table(relation.clone(), table.clone())
            .map_err(|error| StorageBackendError::backend("foreign definition admission", error))?;
        self.persist_foreign_table_definition(&relation, &table)?;
        self.publication.publish_foreign_catalog(next);
        self.changes.catalog_registry_changed();
        self.changes.prepared_relation_changed(&relation);
        Ok(Some(true))
    }

    pub fn clear_foreign_table_default_dependency(
        &self,
        table_name: &str,
        column_name: &str,
    ) -> StorageBackendResult<Option<bool>> {
        self.update_foreign_table_definition(table_name, |table| {
            Ok(declarations::clear_foreign_column_default(
                &mut table.columns,
                column_name,
            ))
        })
    }

    pub fn drop_foreign_table_constraint_dependency(
        &self,
        table_name: &str,
        constraint_name: &str,
    ) -> StorageBackendResult<Option<bool>> {
        self.update_foreign_table_definition(table_name, |table| {
            Ok(declarations::remove_foreign_constraint(
                &mut table.columns,
                &mut table.checks,
                constraint_name,
            ))
        })
    }

    pub fn drop_foreign_table_column_dependency(
        &self,
        table_name: &str,
        column_name: &str,
    ) -> StorageBackendResult<Option<bool>> {
        let relation =
            RelationIdentity::from_legacy_name(table_name).map_err(StorageBackendError::Other)?;
        let Some(mut table) = self.registry.tables().get(&relation).cloned() else {
            return Ok(None);
        };
        let Some(column_index) = table
            .columns
            .iter()
            .position(|column| column.name == column_name)
        else {
            return Ok(Some(false));
        };
        let dependent_views =
            view_references::views_depending_on_column(&self.views, table_name, column_name)?;
        if !dependent_views.is_empty() {
            return Err(StorageBackendError::Other(format!(
                "cannot drop generated column `{table_name}`.`{column_name}` while dependent view(s) `{}` remain",
                dependent_views.join("`, `")
            )));
        }
        declarations::validate_foreign_column_removal(&table.columns, table_name, column_name)
            .map_err(StorageBackendError::Other)?;
        self.events
            .handle_drop_column_event_dependencies(table_name, column_name, false)
            .map_err(|error| StorageBackendError::Other(error.to_string()))?;
        let dropped = uqa_sql::catalog::relation_attributes::DroppedAttribute::from_column(
            &table.columns[column_index],
            column_index,
            true,
            0,
        )
        .map_err(|error| StorageBackendError::backend("dropped foreign attribute", error))?;
        declarations::remove_foreign_column(&mut table.columns, &mut table.checks, column_name);
        let mut security = self
            .registry
            .security()
            .get(&relation)
            .cloned()
            .ok_or_else(|| {
                StorageBackendError::Other(format!(
                    "foreign table `{table_name}` has no security metadata"
                ))
            })?;
        let location = self.tuples.allocate_relation_tuple(
            crate::catalog::identity::tuple_heap::RelationTupleKind::Attribute,
        )?;
        security.drop_attribute(column_name, &dropped, location);
        table.dropped_attributes.push(dropped);
        let mut next = self.publication.foreign_catalog();
        next.insert(relation.clone(), table.clone(), security.clone())
            .map_err(|error| StorageBackendError::backend("foreign column admission", error))?;
        table.persist(self.catalog, &relation, &security)?;
        self.publication.publish_foreign_catalog(next);
        self.changes.catalog_registry_changed();
        self.changes.prepared_relation_changed(&relation);
        Ok(Some(true))
    }

    pub fn detach_foreign_table_sequence_provenance(
        &self,
        sequence: &str,
    ) -> StorageBackendResult<bool> {
        let mut updates = Vec::new();
        for (relation, table) in self.registry.tables().iter() {
            let mut table = table.clone();
            let changed =
                declarations::detach_foreign_sequence_provenance(&mut table.columns, sequence);
            if changed {
                updates.push((relation.clone(), table));
            }
        }
        let mut next = self.publication.foreign_catalog();
        for (relation, table) in &updates {
            next.replace_table(relation.clone(), table.clone())
                .map_err(|error| {
                    StorageBackendError::backend("foreign dependency admission", error)
                })?;
        }
        for (relation, table) in &updates {
            self.persist_foreign_table_definition(relation, table)?;
        }
        for (_, table) in &updates {
            self.changes.prepared_catalog_changed(
                crate::statement::prepared::invalidation::PreparedCatalogChange::Relation(
                    table.relation_oids().relation,
                ),
            );
        }
        let changed = !updates.is_empty();
        if changed {
            self.publication.publish_foreign_catalog(next);
            self.changes.catalog_registry_changed();
        }
        Ok(changed)
    }
}

use crate::catalog::foreign::reads::ForeignRegistryReads;
