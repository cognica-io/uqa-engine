//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Move index ownership and foreign key targets to a replacement in the same catalog transaction.

use super::{
    index_definition, invalid, schema::OwnerChange, CatalogIndexRow, IndexRegistryChange,
    IndexRegistryContext, StorageBackendResult,
};
use crate::schema::indexes::{concurrent::PendingIndex, creation::IndexCreationContext};
use std::collections::BTreeMap;
use uqa_sql::catalog::index::IndexState;

pub(in crate::schema::indexes) fn swap(
    registry: &IndexRegistryContext<'_>,
    creation: &IndexCreationContext<'_>,
    indexes: &[PendingIndex],
) -> StorageBackendResult<Vec<CatalogIndexRow>> {
    let mut changes = Vec::with_capacity(indexes.len() * 2);
    let mut retired = Vec::with_capacity(indexes.len());
    let mut reserved = std::collections::BTreeSet::new();
    let mut replacements = BTreeMap::new();
    let mut owners = BTreeMap::new();
    let current = registry.publication.index_catalog();
    for index in indexes {
        let original = index
            .original
            .as_ref()
            .ok_or_else(|| invalid("replacement lost its original index"))?;
        let old = current
            .get(original)
            .ok_or_else(|| invalid("original index disappeared"))?;
        let fresh = index.current(registry, IndexState::Ready)?;
        let mut old_definition = index_definition(old)?;
        let mut new_definition = index_definition(&fresh)?;
        let old_id = old_definition
            .catalog
            .as_ref()
            .ok_or_else(|| invalid("missing original address"))?
            .identity
            .object_id;
        if let Some(owner) = old_definition.relationships.owning_constraint {
            owners.insert(owner, index.binding.identity);
        }
        replacements.insert(old_id, index.binding.identity.object_id);
        new_definition.relationships = std::mem::take(&mut old_definition.relationships);
        new_definition.clustered = std::mem::take(&mut old_definition.clustered);
        new_definition.state = IndexState::Valid;
        // Remove planner visibility without enabling writes on a failed, never-built original.
        if old_definition.state.valid() {
            old_definition.state = IndexState::Ready;
        }
        let mut former = old.clone();
        former.relation =
            super::super::concurrent::derived_name(creation, original, "ccold", |candidate| {
                !reserved.contains(candidate)
            })?;
        reserved.insert(former.relation.name.clone());
        former.definition_json = Some(serde_json::to_string(&old_definition)?);
        let mut replacement = fresh.clone();
        replacement.relation = original.clone();
        replacement.definition_json = Some(serde_json::to_string(&new_definition)?);
        retired.push(former.clone());
        changes.push((old.clone(), former));
        changes.push((fresh, replacement));
    }
    let prepared = IndexRegistryChange::prepare_name_changes(registry.publication, changes)?;
    let references = retarget(registry, &replacements, &owners)?;
    for change in &references {
        change
            .current(registry.tables)?
            .persist_candidate(&change.columns, &change.constraints)?;
    }
    for change in references {
        let state = change.current(registry.tables)?;
        state.publish_constraints(change.columns, change.constraints)?;
        state.queue_constraint_publication()?;
    }
    prepared.publish(registry.publication)?;
    Ok(retired)
}

fn retarget(
    context: &IndexRegistryContext<'_>,
    replacements: &BTreeMap<[u8; 16], [u8; 16]>,
    owners: &BTreeMap<[u8; 16], uqa_core::catalog_identity::CatalogObjectIdentity>,
) -> StorageBackendResult<Vec<OwnerChange>> {
    let snapshot = context.identities.catalog.current_catalog_snapshot();
    let mut changed = Vec::new();
    for (relation, table) in &snapshot.snapshot().tables {
        let owns = table
            .keys
            .iter()
            .chain(&table.hierarchy.partition_inherited_key_constraints)
            .filter_map(|key| key.catalog_identity)
            .any(|id| owners.contains_key(&id.object_id));
        if !owns
            && !table
                .foreign_keys
                .iter()
                .chain(&table.hierarchy.partition_inherited_foreign_keys)
                .map(|key| key.referenced_index)
                .chain(
                    table
                        .columns
                        .iter()
                        .filter_map(|col| col.references.as_ref())
                        .map(|key| key.referenced_index),
                )
                .flatten()
                .any(|id| replacements.contains_key(&id))
        {
            continue;
        }
        let state = context
            .tables
            .table_state(&relation.qualified_name())?
            .ok_or_else(|| invalid("referencing table disappeared"))?;
        let mut columns = state.columns();
        let mut constraints = state.constraints();
        for key in constraints
            .key_constraints
            .iter_mut()
            .chain(&mut constraints.hierarchy.partition_inherited_key_constraints)
        {
            if let Some(identity) = key
                .catalog_identity
                .and_then(|id| owners.get(&id.object_id))
            {
                key.index_identity = Some(*identity);
            }
        }
        for target in columns
            .iter_mut()
            .filter_map(|col| col.references.as_mut())
            .map(|key| &mut key.referenced_index)
            .chain(
                constraints
                    .foreign_keys
                    .iter_mut()
                    .chain(&mut constraints.hierarchy.partition_inherited_foreign_keys)
                    .map(|key| &mut key.referenced_index),
            )
            .flatten()
        {
            if let Some(replacement) = replacements.get(target) {
                *target = *replacement;
            }
        }
        changed.push(OwnerChange {
            relation: relation.clone(),
            object_id: table.object_id,
            columns,
            constraints,
        });
    }
    Ok(changed)
}
