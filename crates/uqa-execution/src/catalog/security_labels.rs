//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Persist one provider's label per local or shared catalog object address.

use super::text_records;
use std::sync::Arc;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::MemoryBudget,
};
use uqa_sql::{
    ast::RelationPersistence,
    catalog::{
        dependencies::ObjectAddress,
        security_labels::{SecurityLabelKey, SecurityLabels},
    },
    SQLError,
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
    StorageBackendError, StorageBackendResult,
};

mod providers;
mod statement;
pub use providers::{LabelProvider, SecurityLabelCheck, SecurityLabelProviders};
pub use statement::{SecurityLabelContext, SecurityLabelTransactions, SecurityLabelWrite};

const PREFIX: &str = "uqa.security_label.v1:";

fn metadata_key(key: &SecurityLabelKey) -> String {
    let ObjectAddress {
        class_id,
        object_id,
        sub_id,
    } = key.object;
    format!("{PREFIX}{class_id}:{object_id}:{sub_id}:{}", key.provider)
}

fn parse_key(name: &str) -> Option<SecurityLabelKey> {
    let mut parts = name.strip_prefix(PREFIX)?.splitn(4, ':');
    let class_id = text_records::claim_oid(parts.next()?)?;
    let object_id = text_records::claim_oid(parts.next()?)?;
    let sub = parts.next()?;
    let sub_id: i32 = sub.parse().ok()?;
    if sub_id.to_string() != sub {
        return None;
    }
    Some(SecurityLabelKey {
        object: ObjectAddress {
            class_id,
            object_id,
            sub_id,
        },
        provider: parts.next()?.into(),
    })
}

pub trait SecurityLabelPublication {
    fn security_labels(&self) -> SecurityLabels;
    fn security_label_catalog(&self) -> Option<&dyn CatalogFacade>;
    fn security_labels_write(&self) -> Box<dyn std::ops::DerefMut<Target = SecurityLabels> + '_>;
    fn security_labels_changed(&self);
}

fn update(
    publication: &dyn SecurityLabelPublication,
    change: impl FnOnce(&mut SecurityLabels) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let mut registry = publication.security_labels_write();
    let mut labels = registry.clone();
    change(&mut labels)?;
    **registry = labels;
    drop(registry);
    publication.security_labels_changed();
    Ok(())
}

/// The DDL owner holds the target object and label tuple locks until transaction completion.
pub fn set(
    publication: &dyn SecurityLabelPublication,
    key: SecurityLabelKey,
    label: Option<&str>,
    persistence: RelationPersistence,
) -> Result<(), SQLError> {
    let name = metadata_key(&key);
    update(publication, |labels| {
        labels.set_label(key, label, persistence)?;
        if persistence != RelationPersistence::Temporary {
            if let Some(catalog) = publication.security_label_catalog() {
                let write = match label {
                    Some(text) => catalog.set_metadata(&name, text),
                    None => catalog.delete_metadata(&name),
                };
                write.map_err(|err| {
                    uqa_sql::catalog::errors::storage_error("security label", &err)
                })?;
            }
        }
        Ok(())
    })
}

/// Remove labels with their owning object, including each column's labels when the whole relation is dropped.
pub fn remove_objects(
    publication: &dyn SecurityLabelPublication,
    locks: &dyn crate::row_locks::shared_objects::SharedObjectLockSession,
    targets: impl Iterator<Item = ObjectAddress>,
) -> Result<(), SQLError> {
    use crate::row_locks::{shared_objects::CatalogTupleKey, RelationLockMode};
    let labels = publication.security_labels();
    if labels.is_empty() {
        return Ok(());
    }
    let targets: std::collections::BTreeSet<_> = targets.collect();
    let removed: Vec<_> = labels
        .iter()
        .filter(|(key, _)| {
            targets.contains(&key.object) || targets.contains(&key.object.whole_object())
        })
        .map(|(key, label)| (key.clone(), label.temporary))
        .collect();
    if removed.is_empty() {
        return Ok(());
    }
    for (key, _) in &removed {
        let tuple =
            CatalogTupleKey::security_label(key.catalog_relation(), key.object, &key.provider);
        locks
            .acquire_shared_catalog(tuple.lock(), RelationLockMode::AccessExclusive)?
            .retain();
    }
    locks.refresh_shared_catalog()?;
    update(publication, |next| {
        for (key, temporary) in &removed {
            next.remove(key)?;
            if !temporary {
                if let Some(catalog) = publication.security_label_catalog() {
                    catalog.delete_metadata(&metadata_key(key)).map_err(|err| {
                        uqa_sql::catalog::errors::storage_error("delete security label", &err)
                    })?;
                }
            }
        }
        Ok(())
    })
}

fn read(labels: &mut SecurityLabels, name: &str, value: &str) -> StorageBackendResult<()> {
    let key = parse_key(name)
        .ok_or_else(|| StorageBackendError::Other("invalid security label key".into()))?;
    labels
        .set_label(key, Some(value), RelationPersistence::Permanent)
        .map_err(|error| StorageBackendError::backend("restore security label", error))
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    memory: &MemoryBudget,
) -> StorageBackendResult<SecurityLabels> {
    let mut labels = SecurityLabels::with_budget(memory);
    for (name, value) in catalog.metadata_with_prefix(PREFIX)? {
        read(&mut labels, &name, &value)?;
    }
    Ok(labels)
}

pub struct SecurityLabelInput(ImageDecoder<SecurityLabels, StorageBackendError>);

impl SecurityLabelInput {
    pub fn new(
        catalog: Arc<dyn CatalogFacade>,
        limits: CatalogInputLimits,
        mutations: &MemoryBudget,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Self> {
        let mutations = mutations.clone();
        Ok(Self(text_records::decode_rows(
            catalog,
            PREFIX,
            limits,
            control,
            SecurityLabels::with_budget(control.memory()),
            |registry, row, _| read(registry, &row.name, &row.value),
            move |registry| registry.into_mutation_budget(&mutations),
        )?))
    }

    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<SecurityLabels>> {
        self.0
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &SecurityLabels,
    committed: &SecurityLabels,
) -> StorageBackendResult<SecurityLabels> {
    text_records::merge_private(catalog, current, committed, "security labels", metadata_key)
}
