//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lend transactional catalog guards and page stores to large object execution.

use crate::Engine;
use parking_lot::Mutex;
use std::ops::DerefMut;
use uqa_core::memory::ProductionControl;
use uqa_execution::{
    catalog::{
        large_objects::page_store_name, security::roles::locking::RoleLockContext,
        services::CatalogSnapshotSource, CatalogReadView,
    },
    query::large_objects::{
        page_error, DefinitionOperation, LargeObjectContext, LargeObjectDescriptors,
        LargeObjectSession, PageChange, PageStore,
    },
};
use uqa_sql::{catalog::security::large_objects::LargeObjects, SQLError};
use uqa_storage::read_control::StorageReadControl;

impl Engine {
    pub(crate) fn large_object_context(&self) -> LargeObjectContext<'_> {
        LargeObjectContext {
            state: self,
            roles: RoleLockContext {
                roles: self,
                session: self,
            },
            names: self,
            defaults: self,
            labels: self,
            comments: self,
            changes: self,
            writer: self,
            catalog: self.storage.catalog.as_deref(),
        }
    }
}

impl LargeObjectSession for Engine {
    fn read_only(&self) -> bool {
        self.current_transaction_is_read_only()
    }
    fn compatibility_privileges(&self) -> bool {
        self.session.setting("lo_compat_privileges") == "on"
    }
    fn page_control(
        &self,
        control: &ProductionControl<'_>,
    ) -> Result<StorageReadControl, SQLError> {
        control.check()?;
        match control.budget() {
            Some(memory) => Ok(StorageReadControl::new(memory, &self.runtime.cancellation)),
            None => self.query_retention_control(),
        }
    }
    fn descriptors(&self) -> &Mutex<LargeObjectDescriptors> {
        &self.session.large_object_descriptors
    }
    fn objects(&self) -> LargeObjects {
        self.durable.large_objects.read().clone()
    }
    fn objects_write(&self) -> Box<dyn DerefMut<Target = LargeObjects> + '_> {
        Box::new(self.durable.large_objects.write())
    }
    fn snapshot(
        &self,
        oid: u32,
        control: &ProductionControl<'_>,
    ) -> Result<CatalogReadView, SQLError> {
        self.retain_catalog_rows(
            self.catalog_read_view_with_control(control)?,
            uqa_execution::catalog::large_objects::PageSelection::Object(oid),
        )
    }
    fn current_pages(&self, oid: u32) -> Option<PageStore> {
        match self.storage.backend.as_ref() {
            Some(backend) => Some(backend.document_store(&page_store_name(oid)).into()),
            None => self
                .durable
                .large_object_pages
                .read()
                .get(oid)
                .map(|store| store.clone() as PageStore),
        }
    }
    fn with_definition_write(&self, operation: DefinitionOperation<'_>) -> Result<u32, SQLError> {
        self.with_definition_publication(|_| operation())
    }
    fn change_pages(
        &self,
        oid: u32,
        change: PageChange<'_>,
        storage: &StorageReadControl,
    ) -> Result<(), SQLError> {
        self.with_implicit_transaction(|engine| {
            if let Some(backend) = &engine.storage.backend {
                let mut store = backend.document_store(&page_store_name(oid));
                change.apply(store.as_mut(), storage)
            } else {
                engine
                    .durable
                    .large_object_pages
                    .write()
                    .edit(oid, |store| change.apply(store, storage))
            }
            .map_err(page_error)
        })
    }
}
