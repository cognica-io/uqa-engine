//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Durable metadata and transaction-private changes for large objects.

use super::text_records;
use crate::query::document_changes::DocumentChanges;
use std::sync::Arc;
use uqa_core::{
    image_io::{ImageDecodeWindow, ImageDecoder},
    memory::{Budgeted, BudgetedMap, MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::{
    catalog::{
        roles::RoleDefinitions,
        security::{
            authority::AuthorityCatalog,
            large_objects::{LargeObjectMetadata, LargeObjects},
        },
    },
    SQLError,
};
use uqa_storage::{
    catalog::input::CatalogInputLimits, read_control::StorageReadControl, CatalogFacade,
    DocumentStore, PersistentStorageBackend, StorageBackendError, StorageBackendResult,
};

const PREFIX: &str = "uqa.large_object.v1:";

fn metadata_key(oid: u32) -> String {
    format!("{PREFIX}{oid}")
}

/// The storage cache decodes document-store keys as qualified relation names. The zero byte keeps this private schema outside the SQL identifier space.
pub fn page_store_name(oid: u32) -> String {
    uqa_core::RelationIdentity::new("\0uqa.largeobject", format!("lo_{oid:08x}")).qualified_name()
}

/// Page stores selected at the same transaction boundary as the catalog rows.
#[derive(Clone)]
pub enum PageSource {
    Memory(uqa_core::memory::RetainedValue<uqa_storage::large_object::MemoryLargeObjectPages>),
    Persistent(Arc<dyn PersistentStorageBackend>),
    Captured(Arc<Budgeted<CapturedPageStores>>),
}

pub type CapturedPageStores = BudgetedMap<u32, Arc<dyn DocumentStore>>;

/// Physical pages and the read boundary at which they are consumed.
#[derive(Clone, Copy)]
pub enum PageSelection<'a> {
    None,
    /// The scalar finishes reading before its serialized storage transaction returns.
    Statement,
    Object(u32),
    Objects(&'a std::collections::BTreeSet<u32>),
    All,
}

impl PageSelection<'_> {
    /// A serialized transaction supplies the active statement's page store. Readers that outlive it retain the selected rows under the table snapshot allowance.
    pub fn capture(
        self,
        backend: &Arc<dyn PersistentStorageBackend>,
        objects: &LargeObjects,
        control: &StorageReadControl,
    ) -> Result<Option<PageSource>, SQLError> {
        let mut stores = BudgetedMap::new(control.memory());
        let mut copy = |oid| -> Result<(), SQLError> {
            let source = backend.document_store(&page_store_name(oid));
            let rows = crate::query::table_snapshot::capture_documents(
                source.as_ref(),
                &DocumentChanges::default(),
                control,
            )?;
            stores
                .insert(oid, rows)
                .map_err(uqa_core::ValueRetentionError::from)?;
            Ok(())
        };
        match self {
            Self::None => return Ok(None),
            Self::Statement => return Ok(Some(PageSource::Persistent(Arc::clone(backend)))),
            Self::Object(oid) if objects.contains_key(&oid) => copy(oid)?,
            Self::Object(_) => (),
            Self::Objects(selected) => {
                for &oid in selected {
                    if objects.contains_key(&oid) {
                        copy(oid)?;
                    }
                }
            }
            Self::All => {
                for (&oid, _) in objects.iter() {
                    copy(oid)?;
                }
            }
        }
        let stores = Budgeted::new(stores, control.memory().empty_reservation())
            .into_shared()
            .map_err(uqa_core::ValueRetentionError::from)?;
        Ok(Some(PageSource::Captured(stores)))
    }
}

impl PageSource {
    pub(crate) fn store(&self, oid: u32) -> Option<Arc<dyn uqa_storage::DocumentStore>> {
        match self {
            Self::Memory(stores) => stores.get(oid).map(|store| store.clone() as Arc<_>),
            Self::Persistent(backend) => Some(backend.document_store(&page_store_name(oid)).into()),
            Self::Captured(stores) => stores.get(&oid).cloned(),
        }
    }
}

pub fn persist(
    catalog: &dyn CatalogFacade,
    oid: u32,
    metadata: Option<&LargeObjectMetadata>,
) -> Result<(), SQLError> {
    let key = metadata_key(oid);
    match metadata {
        None => catalog.delete_metadata(&key),
        Some(metadata) => {
            let text = serde_json::to_string(metadata).map_err(|error| {
                SQLError::Internal(format!("serialize large object metadata: {error}"))
            })?;
            catalog.set_metadata(&key, &text)
        }
    }
    .map_err(|error| {
        uqa_sql::catalog::errors::storage_error("persist large object metadata", &error)
    })
}

pub fn merge_private(
    catalog: Option<&dyn CatalogFacade>,
    current: &LargeObjects,
    committed: &LargeObjects,
) -> StorageBackendResult<LargeObjects> {
    text_records::merge_private(catalog, current, committed, "large object", |&oid| {
        metadata_key(oid)
    })
}

fn decode(
    objects: &mut LargeObjects,
    key: &str,
    text: &str,
    control: &ProductionControl<'_>,
) -> StorageBackendResult<()> {
    let oid = key
        .strip_prefix(PREFIX)
        .and_then(text_records::claim_oid)
        .ok_or_else(|| StorageBackendError::Other("invalid large object metadata key".into()))?;
    objects
        .read_stored(oid, text, control)
        .map_err(|error| StorageBackendError::backend("large object metadata", error))
}

pub fn restore(
    catalog: &dyn CatalogFacade,
    roles: &RoleDefinitions,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> StorageBackendResult<LargeObjects> {
    let control = ProductionControl::new(memory, cancellation, cancellation);
    control.check()?;
    let mut objects = LargeObjects::with_budget(memory);
    for (key, text) in catalog.metadata_with_prefix(PREFIX)? {
        decode(&mut objects, &key, &text, &control)?;
    }
    if !objects.is_empty() {
        AuthorityCatalog::new(roles, memory, cancellation)
            .and_then(|authority| authority.large_objects(&objects))
            .map_err(|error| {
                StorageBackendError::backend("large object metadata authority", error)
            })?;
    }
    Ok(objects)
}

pub struct LargeObjectCatalogInput(ImageDecoder<LargeObjects, StorageBackendError>);

impl LargeObjectCatalogInput {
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
            LargeObjects::with_budget(control.memory()),
            |objects, row, control| decode(objects, &row.name, &row.value, control),
            move |objects| objects.into_mutation_budget(&mutations),
        )?))
    }

    pub fn advance(&mut self, steps: usize) -> StorageBackendResult<Option<LargeObjects>> {
        self.0
            .advance(&mut std::io::empty(), ImageDecodeWindow { bytes: 1, steps })
    }
}
