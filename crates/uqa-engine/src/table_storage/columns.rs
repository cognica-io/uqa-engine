//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Column registration, index rebuild, and table or column rename.

use super::{
    table_next_id_metadata_key, table_not_found, Engine, RelationIdentity, StorageBackendError,
    StorageBackendResult,
};
use crate::VectorIndexSpec;
use uqa_execution::catalog::identity::tuple_heap::{RelationTupleAllocator, RelationTupleKind};
use uqa_execution::schema::relation_alteration::RelationRenameDependencies;

impl Engine {
    /// Append a column to the schema. No data migration is needed because
    /// the document store is sparse; rows missing the column read back as
    /// `Value::Null`.
    pub fn register_column(
        &self,
        table: &str,
        column: uqa_sql::ast::ColumnDef,
    ) -> StorageBackendResult<()> {
        self.try_register_column(table, column)
    }

    pub(crate) fn try_register_column(
        &self,
        table: &str,
        column: uqa_sql::ast::ColumnDef,
    ) -> StorageBackendResult<()> {
        self.with_implicit_storage_definition_transaction(|engine| {
            engine.try_register_column_inner(table, column, None)
        })
    }

    pub(super) fn try_register_column_inner(
        &self,
        table: &str,
        column: uqa_sql::ast::ColumnDef,
        check_columns: Option<&[uqa_sql::ast::ColumnDef]>,
    ) -> StorageBackendResult<()> {
        uqa_execution::schema::publication::register_column(
            &self.schema_publication_context(),
            table,
            column,
            check_columns,
            &[],
        )
    }

    /// Drop a column and the copies its inheritors have from no other source, as `ALTER TABLE ... DROP COLUMN` does without `CASCADE`. Returns `false` when the table or column does not exist.
    pub fn drop_column(&self, table: &str, column: &str) -> StorageBackendResult<bool> {
        use uqa_execution::schema::columns::deletion::ColumnDrop;
        use uqa_execution::schema::deletion::CatalogRemovalInputs;
        self.with_implicit_definition_transaction(|engine| {
            let Some(canonical) = engine
                .resolve_table_ddl_target(table, "ALTER TABLE DROP COLUMN")
                .map_err(|error| uqa_sql::SQLError::Internal(error.to_string()))?
            else {
                return Ok(false);
            };
            let outcome = uqa_execution::schema::columns::deletion::drop_column(
                &engine.catalog_removal_context(),
                &canonical,
                column,
                (true, false, true),
                &mut |_| {
                    Err(uqa_sql::SQLError::Internal(
                        "a recursive column drop keeps no inherited copy".into(),
                    ))
                },
            )?;
            Ok(matches!(outcome, ColumnDrop::Dropped))
        })
        .map_err(|error| {
            uqa_storage::StorageBackendError::backend("ALTER TABLE DROP COLUMN", error)
        })
    }

    pub(crate) fn try_drop_vector_indexes_for_column(
        &self,
        table: &str,
        column: &str,
    ) -> StorageBackendResult<bool> {
        self.with_implicit_storage_transaction(|engine| {
            engine.try_drop_vector_indexes_for_column_inner(table, column)
        })
    }

    pub(super) fn try_drop_vector_indexes_for_column_inner(
        &self,
        table: &str,
        column: &str,
    ) -> StorageBackendResult<bool> {
        let Some(table_name) = self.resolve_table_ddl_target(table, "ALTER TABLE ALTER COLUMN")?
        else {
            return Ok(false);
        };
        uqa_execution::catalog::index::vectors::remove_for_column_conversion(
            &self.index_registry_context(),
            &table_name,
            column,
            || {
                let state = self
                    .try_table(&table_name)?
                    .ok_or_else(|| table_not_found(&table_name))?;
                let dimensions = state
                    .vector_indexes
                    .read()
                    .get(column)
                    .map(uqa_storage::VectorIndex::dimensions);
                if let Some(dimensions) = dimensions {
                    self.prepare_vector_column_rewrite(&table_name, column, dimensions)?;
                    state.vector_indexes.write().live_mut()?.remove(column)?;
                }
                self.try_save_table_schema(&table_name, &state)
            },
        )?;
        Ok(true)
    }

    pub(crate) fn prepare_vector_column_rewrite(
        &self,
        table: &str,
        column: &str,
        dimensions: u32,
    ) -> StorageBackendResult<()> {
        let table_name = self
            .try_resolve_table_name(table)?
            .ok_or_else(|| table_not_found(table))?;
        let state = self
            .try_table(&table_name)?
            .ok_or_else(|| table_not_found(&table_name))?;
        uqa_execution::schema::indexes::diskann::retire_column(
            &self.index_registry_context(),
            &table_name,
            column,
        )?;
        let canonical = self.build_vector_index_with_mode(
            &table_name,
            column,
            dimensions,
            VectorIndexSpec::BruteForce,
            uqa_storage::VectorIndexOpenMode::Create,
        )?;
        uqa_execution::catalog::index::vectors::prepare_column_rewrite(
            &mut state.vector_indexes.write(),
            column,
            canonical,
        )?;
        Ok(())
    }

    pub(crate) fn try_rebuild_vector_index_for_column(
        &self,
        table: &str,
        column: &str,
        dimensions: u32,
    ) -> StorageBackendResult<bool> {
        self.with_implicit_storage_transaction(|engine| {
            engine.try_rebuild_vector_index_for_column_inner(table, column, dimensions)
        })
    }

    pub(super) fn try_rebuild_vector_index_for_column_inner(
        &self,
        table: &str,
        column: &str,
        dimensions: u32,
    ) -> StorageBackendResult<bool> {
        let table_name = self
            .try_resolve_table_name(table)?
            .ok_or_else(|| table_not_found(table))?;
        let spec = self
            .vector_index_spec_for_column(&table_name, column, dimensions)?
            .unwrap_or(VectorIndexSpec::BruteForce);
        let t = self
            .try_table(&table_name)?
            .ok_or_else(|| table_not_found(&table_name))?;
        self.try_save_table_schema(&table_name, &t)?;
        if uqa_execution::schema::indexes::diskann::create_column(
            &self.index_registry_context(),
            &table_name,
            column,
        )? {
            return Ok(true);
        }
        let rebuilt = self.rebuild_vector_field_with_spec(&table_name, column, dimensions, spec)?;
        if !rebuilt {
            return Err(StorageBackendError::Other(format!(
                "failed to rebuild vector index for `{table_name}`.`{column}`"
            )));
        }
        Ok(true)
    }

    pub fn rename_column(&self, table: &str, from: &str, to: &str) -> StorageBackendResult<bool> {
        self.try_rename_column(table, from, to)
    }

    pub(crate) fn try_rename_column(
        &self,
        table: &str,
        from: &str,
        to: &str,
    ) -> StorageBackendResult<bool> {
        self.with_implicit_storage_definition_transaction(|engine| {
            engine.try_rename_column_inner(table, from, to)
        })
    }

    pub(crate) fn update_column_statistics_binding(
        &self,
        table: &super::TableState,
        name: &str,
        renamed_to: Option<&str>,
    ) -> StorageBackendResult<()> {
        let retained = self
            .query_retention_control()
            .map_err(|error| StorageBackendError::backend("column statistics resources", error))?;
        let mut current = table.column_stats.write();
        *current = current
            .with_column_binding(name, renamed_to, retained.production_control())
            .map_err(|error| StorageBackendError::backend("column statistics binding", error))?;
        Ok(())
    }

    fn publish_renamed_column(
        &self,
        t: &super::TableState,
        from: &str,
        to: &str,
    ) -> StorageBackendResult<()> {
        let mut columns = t.columns.write();
        let mut next = columns.clone();
        uqa_sql::schema::columns::publication::rename_column(&mut next, from, to);
        columns.publish(next)?;
        drop(columns);
        if from != to {
            let location = self.allocate_relation_tuple(RelationTupleKind::Attribute)?;
            self.update_column_statistics_binding(t, from, Some(to))?;
            t.security.write().rename_attribute(from, to, location);
        }
        let mut hierarchy = t.hierarchy.read().clone();
        uqa_sql::schema::columns::publication::rename_local_column(&mut hierarchy, from, to);
        t.hierarchy.write().publish(hierarchy)?;
        uqa_sql::schema::columns::publication::rename_key_columns(
            &mut t.key_constraints.write(),
            from,
            to,
        );
        {
            let mut fts = t.fts_fields.write();
            for f in fts.iter_mut() {
                if f == from {
                    *f = to.to_string();
                }
            }
        }
        Ok(())
    }

    fn rename_document_fields(
        &self,
        table_name: &str,
        table: &super::TableState,
        from: &str,
        to: &str,
    ) -> StorageBackendResult<()> {
        let ids = table.document_store.read().doc_ids()?;
        for doc_id in ids {
            let Some(mut doc) = table.document_store.read().get(doc_id)? else {
                continue;
            };
            if let Some(value) = doc.remove(from) {
                doc.insert(to.to_string(), value);
                self.rewrite_document_for_schema_change(table_name, doc_id, doc)
                    .map_err(|err| StorageBackendError::Other(err.to_string()))?;
            }
        }
        Ok(())
    }

    fn bind_renamed_vector_field(
        &self,
        table: &str,
        field: &str,
        dimensions: u32,
        restore: bool,
    ) -> StorageBackendResult<()> {
        let Some(spec) = self.vector_index_spec_for_column(table, field, dimensions)? else {
            return Ok(());
        };
        let bound = if restore {
            self.restore_vector_field_index(table, field, dimensions, spec)?
        } else {
            self.rebuild_vector_field_with_spec(table, field, dimensions, spec)?
        };
        if !bound {
            return Err(StorageBackendError::Other(format!(
                "failed to bind renamed vector index for `{table}`.`{field}`"
            )));
        }
        Ok(())
    }

    pub(super) fn try_rename_column_inner(
        &self,
        table: &str,
        from: &str,
        to: &str,
    ) -> StorageBackendResult<bool> {
        let Some(table_name) = self.resolve_table_ddl_target(table, "ALTER TABLE RENAME COLUMN")?
        else {
            return Ok(false);
        };
        let Some(t) = self.try_table(table)? else {
            return Ok(false);
        };
        {
            let columns = t.columns.read();
            if !columns.iter().any(|candidate| candidate.name == from) {
                return Ok(false);
            }
            if from != to && columns.iter().any(|candidate| candidate.name == to) {
                return Ok(false);
            }
        }
        let analyzer_binding = if from != to && t.fts_fields().iter().any(|field| field == from) {
            Some(self.current_field_analyzer_binding(&table_name, &t, from)?)
        } else {
            None
        };
        let indexes = uqa_execution::schema::indexes::references::column_rename(
            &self.durable.catalog_indexes.read(),
            &table_name,
            from,
            to,
        )?;
        let analyzers = self
            .durable
            .table_field_analyzers
            .read()
            .with_renamed_field(&table_name, from, to)?;
        let dependencies = self.column_rename_context();
        dependencies
            .rewrite_definitions(&table_name, t.relation_oids().relation, from, to)
            .map_err(|error| StorageBackendError::backend("rewrite column definitions", error))?;
        self.rewrite_column_rename_dependencies(&table_name, from, to)?;
        Self::value_indexes_clear(&t)?;
        self.publish_renamed_column(&t, from, to)?;
        // Schema rewrites index the renamed source immediately, so its exact revisions must move before the first document write.
        if let Some(binding) = &analyzer_binding {
            binding.install(to, t.inverted_index.write().as_mut())?;
        }
        *self.durable.table_field_analyzers.write() = analyzers;
        let vector_rename = uqa_execution::catalog::index::vectors::detach_for_column_rename(
            &mut t.vector_indexes.write(),
            from,
        )?;
        let vector_dimensions = vector_rename.as_ref().map(|rename| rename.dimensions);
        let retained_vector = vector_rename.and_then(|rename| rename.retained);
        let restore_vector = retained_vector.is_some();
        self.rename_document_fields(&table_name, &t, from, to)?;
        if analyzer_binding.is_some() {
            t.inverted_index
                .write()
                .remove_field_analyzers(from)
                .map_err(StorageBackendError::Other)?;
        }
        if let Some(index) = retained_vector {
            t.vector_indexes
                .write()
                .live_mut()?
                .insert_handle(to.into(), index)?;
        } else if let Some(dimensions) = vector_dimensions {
            self.create_vector_field(&table_name, to, dimensions)?;
        }
        indexes.publish(self)?;
        if self.is_persistent() {
            self.persist_column_rename(
                &table_name,
                &t,
                from,
                to,
                vector_dimensions,
                restore_vector,
            )?;
        }
        let relation = Self::resolved_relation_identity(&table_name)?;
        dependencies
            .rewrite_routines_and_events(&relation, &table_name, from, to)
            .map_err(|error| {
                StorageBackendError::backend("rewrite column routines and events", error)
            })?;
        self.mark_column_stats_dirty(&table_name, &t)?;
        self.refresh_value_indexes_for_table(&table_name)?;
        self.note_prepared_table_change(&t);
        Ok(true)
    }

    fn persist_column_rename(
        &self,
        table_name: &str,
        t: &crate::TableState,
        from: &str,
        to: &str,
        vector_dimensions: Option<u32>,
        restore_vector: bool,
    ) -> StorageBackendResult<()> {
        if let Some(catalog) = self.storage.catalog.as_ref() {
            catalog.rename_column_data(table_name, from, to)?;
            Self::rename_column_stats_extensions(
                catalog.as_ref(),
                table_name,
                t.object_id(),
                from,
                to,
            )?;
        }
        self.try_save_table_schema(table_name, t)?;
        if let Some(dimensions) = vector_dimensions {
            self.bind_renamed_vector_field(table_name, to, dimensions, restore_vector)?;
        }
        Ok(())
    }

    pub fn rename_table(&self, from: &str, to: &str) -> StorageBackendResult<bool> {
        self.try_rename_table(from, to)
    }

    pub(crate) fn try_rename_table(&self, from: &str, to: &str) -> StorageBackendResult<bool> {
        self.with_implicit_storage_definition_transaction(|engine| {
            let Some(from) = engine.resolve_table_ddl_target(from, "ALTER TABLE RENAME")? else {
                return Ok(false);
            };
            let source = Self::resolved_relation_identity(&from)?;
            let (schema, name) =
                RelationIdentity::parse_reference(to).map_err(StorageBackendError::Other)?;
            let target =
                RelationIdentity::new(schema.unwrap_or_else(|| source.schema.clone()), name);
            let indexes = uqa_execution::schema::indexes::relocation::prepare_table_indexes(
                &engine.index_registry_context(),
                &engine.relation_creation_context(),
                engine,
                &source,
                &target,
            )
            .map_err(|error| StorageBackendError::backend("prepare table index rename", error))?;
            engine.try_rename_table_inner(&source, &target, indexes)
        })
    }

    fn reserve_table_array_rename(
        &self,
        from: &RelationIdentity,
        to: &RelationIdentity,
    ) -> StorageBackendResult<Option<String>> {
        let state = self
            .require_table(&from.qualified_name())
            .map_err(|error| StorageBackendError::backend("ALTER TABLE array type", error))?;
        let recorded_array = state.row_type_array_name.read().clone();
        uqa_execution::schema::types::relation_arrays::rename(
            &self.relation_creation_context(),
            from,
            to,
            recorded_array.as_deref(),
            state.relation_oids().array_type,
        )
        .map_err(|error| StorageBackendError::backend("ALTER TABLE array type", error))
    }

    /// Rename or move a table inside the caller's storage transaction: `ALTER SCHEMA RENAME` moves every table of a schema this way, so the catalog is refreshed once the whole schema is consistent rather than after each table.
    pub(crate) fn try_rename_table_inner(
        &self,
        from_relation: &RelationIdentity,
        to_relation: &RelationIdentity,
        indexes: uqa_execution::schema::indexes::relocation::PreparedIndexRelocations,
    ) -> StorageBackendResult<bool> {
        let from = from_relation.qualified_name();
        if to_relation.schema != self.temporary_schema_name()
            && !self
                .durable
                .schemas
                .read()
                .contains_key(&to_relation.schema)
        {
            return Err(StorageBackendError::Other(format!(
                "schema `{}` does not exist",
                to_relation.schema
            )));
        }
        let to = to_relation.qualified_name();
        if let Some(kind) = self.relation_kind_at(&to)? {
            return Err(StorageBackendError::Other(format!(
                "relation `{to}` already exists as {kind}"
            )));
        }
        let array_name = self.reserve_table_array_rename(from_relation, to_relation)?;
        let persist_catalog = {
            let tables = self.storage.tables.read();
            let Some(table) = tables.get(from_relation) else {
                return Ok(false);
            };
            if tables.contains_key(to_relation) {
                return Ok(false);
            }
            self.is_persistent()
                && table.persistence != uqa_sql::ast::RelationPersistence::Temporary
        };
        let indexes = indexes.prepare_publication(self).map_err(|error| {
            StorageBackendError::backend("prepare table index publication", error)
        })?;
        let analyzers = self
            .durable
            .table_field_analyzers
            .read()
            .with_renamed_table(&from, &to)?;
        self.rewrite_table_rename_dependencies(&from, &to)?;
        if persist_catalog {
            if let Some(catalog) = self.storage.catalog.as_ref() {
                catalog.rename_table_data(&from, &to)?;
                Self::rename_table_statistics_metadata(catalog.as_ref(), &from, &to)?;
            }
        }
        let location = self.allocate_relation_tuple(RelationTupleKind::Relation)?;
        let mut tables = self.storage.tables.write();
        let Some(state) = tables.rename(from_relation, to_relation.clone())? else {
            return Ok(false);
        };
        drop(tables);
        state.security.write().tuple_locations.relation = Some(location);
        *state.row_type_array_name.write() = array_name;
        uqa_execution::schema::relation_alteration::rewrite_relation_rename_dependents(
            self,
            state.relation_oids().relation,
            from_relation,
            to_relation,
        )?;
        indexes.publish(self)?;
        *self.durable.table_field_analyzers.write() = analyzers;
        if persist_catalog {
            self.rebind_persistent_table_stores(&to, &state)?;
            self.try_save_table_schema(&to, &state)?;
            if state.columns.read().iter().any(|column| {
                column
                    .auto_increment
                    .as_ref()
                    .is_some_and(uqa_sql::ast::AutoIncrement::is_legacy)
            }) {
                self.persist_next_id(&to)?;
            }
            if let Some(catalog) = self.storage.catalog.as_ref() {
                catalog.set_metadata(&table_next_id_metadata_key(&from), "")?;
            }
        }
        self.mark_column_stats_dirty(&to, &state)?;
        self.refresh_value_indexes_for_table(&to)?;
        self.rename_constraint_transaction_relation(from_relation, to_relation);
        self.note_prepared_table_change(&state);
        self.clear_regtype_output_cache();
        Ok(true)
    }
}
