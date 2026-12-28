//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Selected immutable table metadata shares its catalog owner while candidate and canonical names are admitted.

use super::{CatalogReadView, CatalogTableSnapshot, RelationNameResolution, SQLError};
use uqa_core::{
    memory::{Produced, ProductionControl},
    RelationIdentity,
};

mod hierarchy;

impl CatalogReadView {
    /// Stop at the first occupied search-path entry even when the caller
    /// requests another relation kind. Selected keys belong to the snapshot.
    fn select_relation<T>(
        &self,
        resolution: &RelationNameResolution,
        name: &str,
        control: &ProductionControl<'_>,
        lookup: impl Fn(&RelationIdentity) -> Option<T>,
    ) -> Result<Option<T>, SQLError> {
        let candidates = self
            .relation_names()
            .relation_lookup_candidates_with_control(resolution, name, control)?;
        for relation in candidates.iter() {
            control.check()?;
            if let Some(selected) = lookup(relation) {
                return Ok(Some(selected));
            }
            if self.relation_exists(relation) {
                break;
            }
        }
        Ok(None)
    }

    /// Analysis selects a declaration without reading runtime sequence positions or security payloads.
    pub fn sequence_exists_with_control(
        &self,
        resolution: &RelationNameResolution,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        Ok(self
            .select_relation(resolution, name, control, |relation| {
                self.snapshot
                    .definitions
                    .sequences
                    .contains_key(relation)
                    .then_some(())
            })?
            .is_some())
    }

    pub fn virtual_relation_resolved_with_control(
        &self,
        resolution: &RelationNameResolution,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<uqa_sql::catalog::VirtualRelation>, SQLError> {
        self.select_relation(resolution, name, control, |relation| {
            uqa_sql::catalog::VirtualRelation::at(&relation.schema, &relation.name)
        })
    }

    pub fn view_resolved_with_control(
        &self,
        resolution: &RelationNameResolution,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<&crate::catalog::view::StoredView>, SQLError> {
        Ok(self
            .view_entry_resolved_with_control(resolution, name, control)?
            .map(|(_, value)| value))
    }

    pub(crate) fn view_entry_resolved_with_control(
        &self,
        resolution: &RelationNameResolution,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<(&RelationIdentity, &crate::catalog::view::StoredView)>, SQLError> {
        self.select_relation(resolution, name, control, |relation| {
            self.snapshot.definitions.views.get_key_value(relation)
        })
    }

    pub fn foreign_table_resolved_with_control(
        &self,
        resolution: &RelationNameResolution,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<&crate::catalog::foreign::StoredForeignTable>, SQLError> {
        Ok(self
            .foreign_table_entry_resolved_with_control(resolution, name, control)?
            .map(|(_, value)| value))
    }

    pub(crate) fn foreign_table_entry_resolved_with_control(
        &self,
        resolution: &RelationNameResolution,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<
        Option<(
            &RelationIdentity,
            &crate::catalog::foreign::StoredForeignTable,
        )>,
        SQLError,
    > {
        self.select_relation(resolution, name, control, |relation| {
            self.snapshot
                .definitions
                .foreign_tables
                .get_key_value(relation)
        })
    }

    pub fn table_resolved_with_control(
        &self,
        resolution: &RelationNameResolution,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<&CatalogTableSnapshot>, SQLError> {
        Ok(self
            .table_entry_resolved_with_control(resolution, name, control)?
            .map(|(_, value)| value))
    }

    pub(crate) fn table_entry_resolved_with_control(
        &self,
        resolution: &RelationNameResolution,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<(&RelationIdentity, &CatalogTableSnapshot)>, SQLError> {
        self.select_relation(resolution, name, control, |relation| {
            self.snapshot.tables.get_key_value(relation)
        })
    }

    pub fn view_name_resolved_with_control(
        &self,
        resolution: &RelationNameResolution,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<String>>, SQLError> {
        self.view_entry_resolved_with_control(resolution, name, control)?
            .map(|(relation, _)| {
                relation
                    .qualified_name_with_control(control)
                    .map_err(Into::into)
            })
            .transpose()
    }
    pub fn table_name_resolved_with_control(
        &self,
        resolution: &RelationNameResolution,
        name: &str,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<String>>, SQLError> {
        self.table_entry_resolved_with_control(resolution, name, control)?
            .map(|(relation, _)| {
                relation
                    .qualified_name_with_control(control)
                    .map_err(Into::into)
            })
            .transpose()
    }
}
