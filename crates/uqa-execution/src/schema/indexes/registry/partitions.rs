//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Materialize index ancestry from prepared table and constraint candidates.

use super::{index_definition, invalid, metadata_error, IndexCatalogIdentity, IndexDefinition};
use crate::catalog::{CatalogReadSnapshot, CatalogReadView};
use std::collections::{BTreeMap, BTreeSet, VecDeque};
use uqa_core::RelationIdentity;
use uqa_sql::{
    ast::{IndexKey, TableKeyConstraint, TableKeyConstraintKind},
    catalog::index::{can_attach_index, IndexAttachmentShape, PartitionIndexMatch},
    schema::{constraint_metadata::CatalogObjectAllocator, indexes::names::IndexNameCatalog},
    SQLError,
};
use uqa_storage::{CatalogIndexRow, StorageBackendResult};

pub(super) enum PartitionBuild<T> {
    Enter(String),
    Finish(String, Option<T>),
}

/// Schedule physical index publication in partition-bound order. A new partitioned index completes after its children. Adopting an existing index completes that partition and its existing descendants need no builds.
pub(super) fn take_builds(
    partitions: Vec<uqa_sql::semantics::partition::PartitionTreeNode>,
    builds: &mut Vec<CatalogIndexRow>,
    root: Option<&CatalogIndexRow>,
) -> StorageBackendResult<Vec<PartitionBuild<CatalogIndexRow>>> {
    struct Pending {
        table_id: [u8; 16],
        index_id: Option<[u8; 16]>,
        build: Option<PartitionBuild<usize>>,
    }

    if partitions.is_empty() {
        return Ok(Vec::new());
    }
    let root = root.ok_or_else(|| invalid("partitioned index has no root"))?;
    let root_id = index_definition(root)?
        .catalog
        .ok_or_else(|| invalid("partitioned index has no identity"))?
        .identity
        .object_id;
    // An unrelated index on the same table can also need physical publication. Select this command's children by their declared parent identity.
    let mut children = BTreeMap::new();
    for (position, row) in builds.iter().enumerate() {
        let definition = index_definition(row)?;
        if let Some(parent) = definition.relationships.parent_index {
            let identity = definition
                .catalog
                .ok_or_else(|| invalid("partition index has no identity"))?
                .identity
                .object_id;
            if children
                .insert((parent, row.table_name.clone()), (position, identity))
                .is_some()
            {
                return Err(invalid("duplicate child index for a partition"));
            }
        }
    }
    let mut parents = Vec::<Pending>::new();
    let mut order = Vec::with_capacity(partitions.len());
    for node in partitions {
        while parents
            .last()
            .is_some_and(|parent| parent.table_id != node.parent_object_id)
        {
            order.extend(parents.pop().expect("open partition").build);
        }
        let parent_index = parents
            .last()
            .map_or(Some(root_id), |parent| parent.index_id);
        let child = parent_index.and_then(|parent| children.remove(&(parent, node.table.clone())));
        if child.is_some() {
            order.push(PartitionBuild::Enter(node.table.clone()));
        }
        let build = parent_index
            .map(|_| PartitionBuild::Finish(node.table, child.map(|(position, _)| position)));
        parents.push(Pending {
            table_id: node.object_id,
            index_id: child.map(|(_, id)| id),
            build,
        });
    }
    order.extend(parents.into_iter().rev().filter_map(|parent| parent.build));
    let mut rows: Vec<_> = builds.drain(..).map(Some).collect();
    let ordered = order
        .into_iter()
        .map(|step| match step {
            PartitionBuild::Enter(table) => PartitionBuild::Enter(table),
            PartitionBuild::Finish(table, position) => {
                PartitionBuild::Finish(table, position.and_then(|i| rows[i].take()))
            }
        })
        .collect();
    builds.extend(rows.into_iter().flatten());
    Ok(ordered)
}

/// `PostgreSQL` considers parent indexes in OID order. Equivalent keys
/// consume distinct child indexes, so a rename cannot change their pairing.
fn partition_parents(
    catalog: &CatalogReadView,
    rows: &crate::catalog::index::registry::CatalogIndexes,
) -> StorageBackendResult<VecDeque<RelationIdentity>> {
    let mut parents = Vec::new();
    for (name, row) in rows.iter() {
        let table = RelationIdentity::from_legacy_name(&row.table_name).map_err(invalid)?;
        let state = catalog
            .snapshot()
            .tables
            .get(&table)
            .ok_or_else(|| invalid("partitioned index has no table"))?;
        if state.hierarchy.partition_spec.is_some() {
            let address = index_definition(row)?
                .catalog
                .ok_or_else(|| invalid("partitioned index has no identity"))?;
            parents.push((address.identity.oid, name.clone()));
        }
    }
    parents.sort_unstable_by_key(|(oid, _)| *oid);
    Ok(parents.into_iter().map(|(_, name)| name).collect())
}

pub(in crate::schema::indexes) fn materialize(
    catalog: &CatalogReadView,
    rows: &mut crate::catalog::index::registry::CatalogIndexes,
    allocator: &mut dyn CatalogObjectAllocator,
) -> StorageBackendResult<()> {
    let mut pending = partition_parents(catalog, rows)?;
    let mut visited = BTreeSet::new();
    while let Some(name) = pending.pop_front() {
        let parent = rows
            .get(&name)
            .ok_or_else(|| invalid("index candidate disappeared"))?
            .clone();
        let parent_definition = index_definition(&parent)?;
        let identity = parent_definition
            .catalog
            .as_ref()
            .ok_or_else(|| invalid("partitioned index has no identity"))?;
        if !visited.insert(identity.identity.object_id) {
            continue;
        }
        let parent_keys =
            IndexKey::read_stored_uncontrolled(&parent.columns_json).map_err(|error| {
                uqa_storage::StorageBackendError::backend("partition parent index keys", error)
            })?;
        let parent_kind = constraint_kind(catalog, &parent, &parent_definition)?;
        // A previously published parent makes a new edge while attaching a
        // table. A new parent defines its index across existing partitions.
        let operation = if catalog
            .snapshot()
            .definitions
            .catalog_indexes
            .get(&parent.relation)
            .map(index_definition)
            .transpose()?
            .and_then(|old| old.catalog)
            .is_some_and(|old| old.identity.object_id == identity.identity.object_id)
        {
            PartitionIndexMatch::AttachPartition
        } else {
            PartitionIndexMatch::DefineIndex
        };
        for (child_name, child) in catalog.snapshot().tables.iter().filter(|(_, child)| {
            child.hierarchy.is_partition()
                && child
                    .hierarchy
                    .parents
                    .first()
                    .is_some_and(|name| name == &parent.table_name)
        }) {
            let chosen = matching_child(
                catalog,
                rows,
                child_name,
                identity.identity.object_id,
                operation,
                &IndexAttachmentShape {
                    method: &parent.index_type,
                    keys: &parent_keys,
                    definition: &parent_definition,
                    constraint_kind: parent_kind,
                },
            )?;
            let mut row = if let Some(chosen) = chosen {
                rows.get(&chosen).expect("retained candidate").clone()
            } else {
                if parent_kind.is_some() {
                    return Err(invalid(format!(
                        "prepared partition `{}` has no matching owned key index",
                        child_name.qualified_name()
                    )));
                }
                let attributes = parent_definition.attribute_names(&parent_keys);
                let name = uqa_sql::schema::indexes::names::allocate_index_name_from_attributes(
                    &CandidateNames {
                        catalog,
                        snapshot: catalog.snapshot(),
                        rows,
                    },
                    child_name,
                    &attributes,
                )
                .map_err(|error| uqa_storage::StorageBackendError::backend("index name", error))?;
                let mut definition = parent_definition.clone();
                definition.catalog = Some(
                    IndexCatalogIdentity::allocate(child.object_id, allocator)
                        .map_err(metadata_error)?,
                );
                definition.relationships.owning_constraint = None;
                definition.relationships.parent_index = None;
                CatalogIndexRow {
                    relation: RelationIdentity::new(&child_name.schema, name),
                    table_name: child_name.qualified_name(),
                    definition_json: Some(serde_json::to_string(&definition)?),
                    ..parent.clone()
                }
            };
            let mut definition = index_definition(&row)?;
            definition.relationships.parent_index = Some(identity.identity.object_id);
            row.definition_json = Some(serde_json::to_string(&definition)?);
            if child.hierarchy.partition_spec.is_some() {
                pending.push_back(row.relation.clone());
            }
            rows.insert(row, child.persistence)?;
        }
    }
    Ok(())
}

pub(in crate::schema::indexes) fn constraint_kind(
    catalog: &CatalogReadView,
    row: &CatalogIndexRow,
    definition: &IndexDefinition,
) -> StorageBackendResult<Option<TableKeyConstraintKind>> {
    let Some(owner) = definition.relationships.owning_constraint else {
        return Ok(None);
    };
    let relation = RelationIdentity::from_legacy_name(&row.table_name).map_err(invalid)?;
    let kind = catalog
        .snapshot()
        .tables
        .get(&relation)
        .and_then(|table| {
            table
                .keys
                .iter()
                .find(|key| key.catalog_identity.is_some_and(|id| id.object_id == owner))
        })
        .map(|key| key.kind)
        .ok_or_else(|| invalid("index has no owning constraint"))?;
    Ok(Some(kind))
}

pub(super) struct CandidateNames<'a> {
    pub catalog: &'a CatalogReadView,
    pub snapshot: &'a CatalogReadSnapshot,
    pub rows: &'a crate::catalog::index::registry::CatalogIndexes,
}

impl IndexNameCatalog for CandidateNames<'_> {
    fn automatic_constraint_names(
        &self,
        table: &str,
    ) -> Result<std::collections::BTreeSet<String>, SQLError> {
        let relation = RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
        Ok(crate::schema::constraints::names::schema_names(
            self.snapshot,
            &relation.schema,
        ))
    }
    fn existing_constraint_names(
        &self,
        table: &str,
    ) -> Result<std::collections::BTreeSet<String>, SQLError> {
        let relation = RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
        Ok(crate::schema::constraints::names::existing_names(
            self.snapshot,
            &relation,
        ))
    }
    fn existing_constraint_keys(&self, table: &str) -> Result<Vec<TableKeyConstraint>, SQLError> {
        let table = RelationIdentity::from_legacy_name(table).map_err(SQLError::Internal)?;
        Ok(self
            .snapshot
            .tables
            .get(&table)
            .map(|table| table.keys.as_ref().clone())
            .unwrap_or_default())
    }

    fn relation_name_available(&self, name: &str) -> Result<bool, SQLError> {
        let name = RelationIdentity::from_legacy_name(name).map_err(SQLError::Internal)?;
        let snapshot = self.snapshot;
        Ok(!self.rows.contains_key(&name)
            && !snapshot.tables.contains_key(&name)
            && !snapshot.definitions.views.contains_key(&name)
            && !snapshot.definitions.foreign_tables.contains_key(&name)
            && !snapshot.definitions.sequences.contains_key(&name)
            && !snapshot.tables.iter().any(|(table, state)| {
                table.schema == name.schema
                    && state
                        .keys
                        .iter()
                        .any(|key| key.name.as_ref() == Some(&name.name))
            })
            && !uqa_sql::catalog::SystemRelation::all().any(|relation| {
                relation.namespace() == name.schema && relation.name() == name.name
            })
            && !crate::catalog::graph::graph_catalog_entries(self.catalog)?
                .iter()
                .any(|graph| {
                    graph.name == name.schema
                        && (name.name == "_label_id_seq"
                            || graph.labels.iter().any(|label| {
                                name.name == label.name
                                    || name.name == format!("{}_id_seq", label.name)
                            }))
                }))
    }
}

/// Detachment retains the child's independent address and contents while removing only the severed inheritance edge.
pub(super) fn detach(
    catalog: &CatalogReadView,
    rows: &mut crate::catalog::index::registry::CatalogIndexes,
) -> StorageBackendResult<()> {
    let parents = rows
        .values()
        .map(|row| {
            Ok((
                index_definition(row)?
                    .catalog
                    .ok_or_else(|| invalid("index has no identity"))?
                    .identity
                    .object_id,
                row.table_name.clone(),
            ))
        })
        .collect::<StorageBackendResult<BTreeMap<_, _>>>()?;
    let mut candidate = rows.clone();
    for row in rows.values() {
        let mut definition = index_definition(row)?;
        let Some(parent) = definition.relationships.parent_index else {
            continue;
        };
        let parent = parents
            .get(&parent)
            .ok_or_else(|| invalid("index parent disappeared"))?;
        let relation = RelationIdentity::from_legacy_name(&row.table_name).map_err(invalid)?;
        let hierarchy = &catalog.snapshot().tables[&relation].hierarchy;
        if !hierarchy.is_partition() || hierarchy.parents.first() != Some(parent) {
            definition.relationships.parent_index = None;
            let mut row = row.clone();
            row.definition_json = Some(serde_json::to_string(&definition)?);
            candidate.replace(row)?;
        }
    }
    *rows = candidate;
    Ok(())
}

fn matching_child(
    catalog: &CatalogReadView,
    rows: &crate::catalog::index::registry::CatalogIndexes,
    child: &RelationIdentity,
    parent_id: [u8; 16],
    operation: PartitionIndexMatch,
    parent: &IndexAttachmentShape<'_>,
) -> StorageBackendResult<Option<RelationIdentity>> {
    let mut choices = Vec::new();
    for row in rows
        .values()
        .filter(|row| row.table_name == child.qualified_name())
    {
        let definition = index_definition(row)?;
        let keys = IndexKey::read_stored_uncontrolled(&row.columns_json).map_err(|error| {
            uqa_storage::StorageBackendError::backend("partition index keys", error)
        })?;
        let already_attached = definition.relationships.parent_index == Some(parent_id);
        if definition.relationships.parent_index.is_some() && !already_attached {
            continue;
        }
        let child_kind = constraint_kind(catalog, row, &definition)?;
        if !already_attached && !operation.accepts_owner(parent.constraint_kind, child_kind) {
            continue;
        }
        if can_attach_index(
            parent,
            &IndexAttachmentShape {
                method: &row.index_type,
                keys: &keys,
                constraint_kind: child_kind,
                definition: &definition,
            },
        ) {
            let address = definition
                .catalog
                .as_ref()
                .ok_or_else(|| invalid("child index has no identity"))?;
            choices.push((
                !already_attached,
                address.identity.oid,
                row.relation.clone(),
            ));
        } else if already_attached {
            return Err(invalid(
                "attached index definition disagrees with its parent",
            ));
        }
    }
    Ok(choices.into_iter().min().map(|(_, _, name)| name))
}
