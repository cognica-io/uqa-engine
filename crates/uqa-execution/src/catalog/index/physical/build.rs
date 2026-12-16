//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compare the original SQL keys and publish their canonical physical values from a single heap scan.

use super::{capture, index_tuple, PhysicalIndexDefinitions};
use crate::{
    catalog::index::value::{ValueIndexBuilder, ValueIndexCache},
    physical::physical_exec_error,
    schema::indexes::{creation::IndexBuildCommand, unique_build::UniqueIndexBuild},
    SharedSpill,
};
use uqa_core::{memory::ProductionVec, DocId, Value};
use uqa_sql::{
    ast::ColumnDef, catalog::index::IndexCatalogIdentity, schema::indexes::options::IndexBuilder,
    SQLError,
};
use uqa_storage::{
    read_control::StorageReadControl, CatalogIndexRow, PersistentStorageBackend, ValueIndexKey,
};

/// Predicate failures occupy an identity slot as NULL. Every admitted expression key is a row, even when its SQL value is NULL.
pub struct CheckedIndexValues {
    pub field: ValueIndexKey,
    rows: SharedSpill,
    comparison: bool,
}

impl PhysicalIndexDefinitions {
    pub fn check_build(
        &self,
        command: IndexBuildCommand<'_>,
        row: &CatalogIndexRow,
        binding: &IndexCatalogIdentity,
        columns: &[ColumnDef],
        control: &StorageReadControl,
    ) -> Result<Option<CheckedIndexValues>, SQLError> {
        if command.builder != IndexBuilder::BTree {
            return Ok(None);
        }
        let table = row.table_name.as_str();
        let selected = self.selected_index(table, binding).ok_or_else(|| {
            SQLError::Internal("selected B-tree has no physical definition".into())
        })?;
        let index = selected.index;
        let definition = &index.definition;
        if !(definition.unique
            || index.uses_comparator()
            || definition
                .key_types
                .iter()
                .any(uqa_sql::expr::type_comparison_can_fail))
            || command
                .keys
                .catalog
                .table_hierarchy(table)?
                .partition_spec
                .is_some()
        {
            return Ok(None);
        }

        let collations = index.collations(columns);
        let mut context = command.keys.rows();
        context.expressions = context
            .expressions
            .with_control(control.production_control());
        let mut capture = if index.stores_tuple(&collations) {
            Some(capture::Rows::new(context.memory.work_mem_bytes()? / 4)?)
        } else {
            None
        };
        UniqueIndexBuild {
            table,
            name: &row.relation.name,
            keys: &index.keys,
            key_types: &definition.key_types,
            order: &definition.column_order,
            predicate: definition.predicate.as_deref(),
            nulls_not_distinct: definition.nulls_not_distinct,
        }
        .check_rows(
            context,
            [table],
            definition.unique,
            command.progress,
            |id, keys| {
                if let Some(rows) = &mut capture {
                    let value = match keys {
                        Some(keys) => {
                            index_tuple(index, keys.to_vec(), &collations, context.expressions)?
                        }
                        None => Value::Null,
                    };
                    rows.push(id, value)?;
                }
                Ok(())
            },
        )?;
        capture
            .map(|rows| {
                Ok(CheckedIndexValues {
                    field: ValueIndexKey::Index(selected.key.clone()),
                    rows: rows.finish()?,
                    comparison: index.uses_comparator(),
                })
            })
            .transpose()
    }
}

impl CheckedIndexValues {
    fn entries(&self) -> Result<impl Iterator<Item = Result<(DocId, Value), SQLError>>, SQLError> {
        Ok(self
            .rows
            .read_rows()
            .map_err(physical_exec_error)?
            .map(|entry| capture::decode(entry.map_err(physical_exec_error)?.row)))
    }

    pub fn install(
        &self,
        backend: Option<&dyn PersistentStorageBackend>,
        table: &str,
        command: IndexBuildCommand<'_>,
        control: &StorageReadControl,
    ) -> Result<ValueIndexCache, SQLError> {
        if let Some(backend) = backend {
            // The durable replacement API takes one complete slice. Charge the decoded entries until the transactional replacement finishes.
            let production = control.production_control();
            let mut entries = ProductionVec::new(production);
            for entry in self.entries()? {
                let (id, value) = entry?;
                let (value, memory) = production.retain_external_value(value)?.into_parts();
                entries.push_produced(production.finish((id, value), memory)?)?;
            }
            let entries = entries.finish()?;
            backend
                .replace_btree_index(table, &self.field, &entries)
                .map_err(|error| {
                    crate::storage_errors::storage_error("publish checked index", &error)
                })?;
        }
        ValueIndexBuilder::from_index_entries(
            &self.field,
            self.comparison,
            command.keys.memory.work_mem_bytes()?,
            self.entries()?,
            control,
            command.progress,
        )
    }
}
