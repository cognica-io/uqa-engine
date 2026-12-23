//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain whole-object and relation locks while changing the objects selected from a catalog snapshot.

use super::CatalogRemovalContext;
use crate::row_locks::{binding::lock_any_relation_identity, RelationLockMode};
use std::collections::BTreeSet;
use uqa_core::RelationIdentity;
use uqa_sql::{catalog::dependencies::ObjectAddress, SQLError};

/// Transaction-retained locks and writer admission for catalog targets discovered from a snapshot.
#[derive(Default)]
pub(crate) struct CatalogChangeLocks {
    objects: BTreeSet<ObjectAddress>,
    relations: BTreeSet<[u8; 16]>,
    writer: bool,
}

impl CatalogChangeLocks {
    /// A wait releases the read snapshot. The caller rediscovers its targets before using it.
    pub(crate) fn lock_objects(
        &mut self,
        context: &CatalogRemovalContext<'_>,
        objects: impl IntoIterator<Item = ObjectAddress>,
    ) -> Result<bool, SQLError> {
        lock_catalog_objects(context, objects, &mut self.objects)
    }

    /// Acquire relation locks before taking the storage writer, then rediscover targets against the writable snapshot.
    pub(crate) fn prepare_write(
        &mut self,
        context: &CatalogRemovalContext<'_>,
        relations: impl IntoIterator<Item = RelationIdentity>,
    ) -> Result<bool, SQLError> {
        if lock_relations(context, relations, &mut self.relations)? {
            return Ok(true);
        }
        if self.writer {
            return Ok(false);
        }
        context.locks.prepare_definition_write()?;
        self.writer = true;
        Ok(true)
    }
}

/// Take the whole-object deletion lock for each non-relation target. Foreign mapping DDL serializes writes on its catalog tuple.
fn lock_catalog_objects(
    context: &CatalogRemovalContext<'_>,
    objects: impl IntoIterator<Item = ObjectAddress>,
    locked: &mut BTreeSet<ObjectAddress>,
) -> Result<bool, SQLError> {
    use crate::row_locks::shared_objects::SharedCatalogLock;
    use uqa_sql::catalog::dependencies::{RELATION_CLASS, USER_MAPPING_CLASS};
    let mut acquired = false;
    for object in objects {
        let object = object.whole_object();
        let lock = match object.class_id {
            RELATION_CLASS => continue,
            USER_MAPPING_CLASS => SharedCatalogLock::Tuple {
                class_id: USER_MAPPING_CLASS,
                oid: object.object_id,
            },
            class_id => SharedCatalogLock::Object {
                class_id,
                oid: object.object_id,
            },
        };
        if locked.insert(object) {
            context
                .shared_locks
                .acquire_shared_catalog(lock, RelationLockMode::AccessExclusive)?
                .retain();
            acquired = true;
        }
    }
    if acquired {
        context.shared_locks.refresh_shared_catalog()?;
    }
    Ok(acquired)
}

/// Lock the plan's relations that are not locked yet. Returns whether any lock was newly taken: waiting for one may have let other sessions change the catalog, so the caller searches again.
fn lock_relations(
    context: &CatalogRemovalContext<'_>,
    relations: impl IntoIterator<Item = RelationIdentity>,
    locked: &mut BTreeSet<[u8; 16]>,
) -> Result<bool, SQLError> {
    // The identities are those the search saw: a wait for one lock can give another relation's name to a new relation.
    let relations = relations.into_iter().collect::<BTreeSet<_>>();
    let ordered = {
        let catalog = context.catalog.catalog_read_view();
        crate::catalog::hierarchy::relation_lock_order(&relations, |identity| {
            catalog
                .snapshot()
                .tables
                .get(identity)
                .map(|table| table.hierarchy.parents.clone())
                .unwrap_or_default()
        })?
    };
    let mut identities = Vec::with_capacity(ordered.len());
    for relation in ordered {
        let name = relation.qualified_name();
        // A relation that has already disappeared leaves the next search without it.
        if let Some(object_id) = context.identities.relation_object_id(&name)? {
            identities.push((name, object_id));
        }
    }
    let mut acquired = false;
    for (name, object_id) in identities {
        if locked.insert(object_id) {
            lock_any_relation_identity(
                context.identities,
                context.locks,
                name,
                object_id,
                RelationLockMode::AccessExclusive,
            )?;
            acquired = true;
        }
    }
    Ok(acquired)
}
