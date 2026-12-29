//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Preserve the identities allocated by uncommitted memory DDL across detachment.

use super::{inconsistent, Engine, StorageBackendResult, TransactionFrame};
use crate::{
    state::{BoundTableSecurity, TableGeneration, TableTupleVersions},
    tables::NewTable,
    TableSchema, TableState, VectorIndexSpec,
};
use serde::{Deserialize, Serialize};
use std::{collections::BTreeSet, sync::Arc};
use uqa_core::{
    catalog_acl::BoundRelationSecurity, catalog_index::CatalogIndexRow, RelationIdentity,
};
use uqa_execution::schema::table_removal::context::TableRemovalPublication;
use uqa_sql::ast::RelationPersistence;
use uqa_storage::RelationSecurityRow;

mod metadata;
use metadata::{MetadataChange, TableSample};

#[derive(Default, Serialize, Deserialize)]
pub(super) struct Changes {
    removed: Vec<(RelationIdentity, [u8; 16])>,
    authority: Vec<AuthorityChange>,
    #[serde(default)]
    metadata: Vec<MetadataChange>,
    created: Vec<Declaration>,
    dropped_indexes: Vec<RelationIdentity>,
    indexes: Vec<(CatalogIndexRow, RelationPersistence)>,
}

#[derive(Serialize, Deserialize)]
struct AuthorityChange {
    name: RelationIdentity,
    object: [u8; 16],
    previous: BoundRelationSecurity,
    security: BoundRelationSecurity,
}

#[derive(Serialize, Deserialize)]
struct Declaration {
    schema: TableSchema,
    rows: [u8; 16],
    next_id: u128,
    allocation_end: Option<uqa_storage::TupleLocation>,
    maps_integer_keys: bool,
    sample: TableSample,
    maintenance: crate::statistics::MaintenanceState,
}

impl Changes {
    pub(super) fn capture(
        engine: &Engine,
        frame: &TransactionFrame,
        keys: &mut BTreeSet<(Arc<str>, uqa_core::DocId)>,
    ) -> StorageBackendResult<Self> {
        let Some(before) = frame.data_snapshot.as_ref() else {
            return Ok(Self::default());
        };
        let mut changes = Self::default();
        let current = engine.storage.tables.read();
        let original = &before.data.tables;
        let mut replaced = BTreeSet::new();
        for (name, old) in original {
            if old.persistence == RelationPersistence::Temporary {
                continue;
            }
            if let Some(table) = current.get(name).filter(|table| {
                use crate::state::CatalogGeneration;
                old.object_id == table.object_id()
                    && **old.storage_generation == *table.storage_generation.read()
                    && CatalogGeneration::ptr_eq(&old.columns, &table.columns.generation())
                    && CatalogGeneration::ptr_eq(
                        &old.table_checks,
                        &table.table_checks.generation(),
                    )
                    && CatalogGeneration::ptr_eq(
                        &old.foreign_keys,
                        &table.foreign_keys.generation(),
                    )
                    && CatalogGeneration::ptr_eq(
                        &old.key_constraints,
                        &table.key_constraints.generation(),
                    )
                    && CatalogGeneration::ptr_eq(
                        &old.row_security,
                        &table.row_security.generation(),
                    )
                    && CatalogGeneration::ptr_eq(&old.hierarchy, &table.hierarchy.generation())
            }) {
                if !crate::state::CatalogGeneration::ptr_eq(
                    &old.security,
                    &table.security.generation(),
                ) {
                    let previous = old.security.row();
                    let security = table.security.read().row();
                    if previous != security {
                        changes.authority.push(AuthorityChange {
                            name: name.clone(),
                            object: old.object_id,
                            previous,
                            security,
                        });
                    }
                }
                if let Some(change) = MetadataChange::capture(engine, name, old, table)? {
                    changes.metadata.push(change);
                }
                continue;
            }
            changes.removed.push((name.clone(), old.object_id));
            replaced.insert(name);
        }
        for (name, table) in current.iter() {
            if table.persistence == RelationPersistence::Temporary
                || (original.contains_key(name) && !replaced.contains(name))
            {
                continue;
            }
            // A replacement owns every surviving tuple, including rows that a
            // rename or metadata-only ALTER never touched in the write set.
            let key: Arc<str> = name.qualified_name().into();
            for id in table.document_store.read().doc_ids()? {
                keys.insert((Arc::clone(&key), id));
            }
            changes
                .created
                .push(Declaration::capture(engine, name, table)?);
            replaced.insert(name);
        }

        // Index DDL can finish without changing the table definition. Preserve
        // independent indexes by applying only the affected registry entries.
        let previous = &before.data.durable.catalog_indexes;
        let indexes = engine.durable.catalog_indexes.read();
        for id in previous.keys() {
            if previous.is_durable(id) && !indexes.contains_key(id) {
                changes.dropped_indexes.push(id.clone());
            }
        }
        for (id, row) in indexes.iter() {
            if !indexes.is_durable(id) {
                continue;
            }
            let owner = Engine::resolved_relation_identity(&row.table_name)?;
            if !replaced.contains(&owner)
                && previous.get(id).is_some_and(|old| std::ptr::eq(old, row))
            {
                continue;
            }
            let table = current.get(&owner).ok_or_else(inconsistent)?;
            changes.indexes.push((row.clone(), table.persistence));
        }
        Ok(changes)
    }

    pub(super) fn install(self, engine: &Engine) -> StorageBackendResult<()> {
        // A privilege change does not own the table's rows. Preserve writes
        // committed by other transactions while this grant was prepared.
        for change in self.authority {
            let tables = engine.storage.tables.read();
            let table = tables.get(&change.name).ok_or_else(inconsistent)?;
            let mut current = table.security.write();
            if table.object_id() != change.object || current.row() != change.previous {
                return Err(inconsistent());
            }
            *current = BoundTableSecurity::from_row(change.security);
        }
        for change in self.metadata {
            change.install(engine)?;
        }
        let mut refresh = BTreeSet::new();
        for id in self.dropped_indexes {
            let mut indexes = engine.durable.catalog_indexes.write();
            let row = indexes.get(&id).ok_or_else(inconsistent)?;
            refresh.insert(row.table_name.clone());
            indexes.remove(&id)?;
        }
        for (name, object) in self.removed {
            if engine
                .storage
                .tables
                .read()
                .get(&name)
                .is_none_or(|table| table.object_id() != object)
            {
                return Err(inconsistent());
            }
            let key = name.qualified_name();
            refresh.remove(&key);
            let indexes = engine.durable.catalog_indexes.read().without_table(&key)?;
            engine.remove_state(&key, &name, indexes)?;
        }
        for declaration in self.created {
            refresh.insert(declaration.schema.relation.qualified_name());
            declaration.install(engine)?;
        }
        for (row, persistence) in self.indexes {
            refresh.insert(row.table_name.clone());
            engine
                .durable
                .catalog_indexes
                .write()
                .insert(row, persistence)?;
        }
        for name in refresh {
            engine.refresh_value_indexes_for_table(&name)?;
        }
        Ok(())
    }
}

impl Declaration {
    fn capture(
        engine: &Engine,
        name: &RelationIdentity,
        table: &TableState,
    ) -> StorageBackendResult<Self> {
        let constraints = table.declared_constraints(Some(*table.columns_declared.read()));
        let schema = table.storage_schema(
            name.clone(),
            &table.columns.read(),
            &table.security(),
            serde_json::to_string(&constraints)?,
        )?;
        let TableTupleVersions::Memory(versions) = &table.tuple_versions else {
            return Err(inconsistent());
        };
        let allocation_end = versions
            .read()
            .allocation_end(table.document_id_namespace());
        Ok(Self {
            schema,
            sample: TableSample::capture(engine, table)?,
            maintenance: table.statistics_maintenance.read().clone(),
            allocation_end,
            rows: table.row_generation(),
            next_id: *table.next_id.read(),
            maps_integer_keys: *table.maps_integer_keys.read(),
        })
    }

    fn install(self, engine: &Engine) -> StorageBackendResult<()> {
        let schema = self.schema;
        let name = schema.relation.qualified_name();
        if engine.relation_kind_at(&name)?.is_some() {
            return Err(inconsistent());
        }
        let (columns, constraints) = Engine::decode_table_definition(&schema, None)?;
        let RelationSecurityRow::Bound(acl) = schema.security else {
            return Err(inconsistent());
        };

        engine.publish_new_table(
            &name,
            schema.relation,
            NewTable {
                statistics: self.sample.decode(engine, self.maintenance)?,
                object_id: schema.object_id,
                generation: TableGeneration {
                    physical: schema.storage_generation,
                    rows: self.rows,
                },
                security: BoundTableSecurity::from_row(acl),
                analyzer: serde_json::from_str(&schema.analyzer_json)?,
                fts_fields: schema.fts_fields,
                columns,
                constraints,
                next_id: self.next_id,
                allocation_end: self.allocation_end,
                maps_integer_keys: self.maps_integer_keys,
            },
        )?;
        for vector in schema.vector_fields {
            engine.restore_vector_field_index(
                &name,
                vector.field,
                vector.dimensions,
                VectorIndexSpec::BruteForce,
            )?;
        }
        Ok(())
    }
}
