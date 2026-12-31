//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! One publication boundary for the table membership and logical roots of a catalog reload.

use super::{Engine, StorageBackendResult};
use crate::state::{DurableCatalogSnapshot, PersistentTableRegistrySnapshot};
use std::sync::atomic::Ordering;

pub(super) enum CatalogSource<'a> {
    Snapshot(Option<&'a uqa_storage::key_value::KeyValueReadRevision>),
    /// The rollback owner restores in-place measurements and publishes undo
    /// events after rebuilding the registry.
    Rollback,
}

struct CatalogReload<'a> {
    engine: &'a Engine,
    tables: Option<PersistentTableRegistrySnapshot<'a>>,
    durable: DurableCatalogSnapshot,
    seen: [u64; 3],
    committed: bool,
}

impl<'a> CatalogReload<'a> {
    fn begin(engine: &'a Engine) -> StorageBackendResult<Self> {
        Ok(Self {
            engine,
            tables: engine
                .storage
                .catalog
                .as_ref()
                .map(|_| engine.storage.tables.persistent_snapshot())
                .transpose()?,
            durable: engine.durable.snapshot(),
            seen: [
                engine.epochs.table_catalog.seen.load(Ordering::Acquire),
                engine.epochs.table_data.seen.load(Ordering::Acquire),
                engine.epochs.catalog_registry.seen.load(Ordering::Acquire),
            ],
            committed: false,
        })
    }

    fn commit(mut self, source: CatalogSource<'_>) {
        // A complete reload replaces the table handles, unlike an incremental
        // refresh. Compare their retained sizes after all fallible work succeeds.
        if let (CatalogSource::Snapshot(_), Some(tables)) = (source, &self.tables) {
            for (name, prior) in tables.tables() {
                let Some(table) = self.engine.storage.tables.read().get(name).cloned() else {
                    continue;
                };
                if !std::sync::Arc::ptr_eq(prior, &table)
                    && prior.object_id() == table.object_id()
                    && !prior
                        .statistics_maintenance
                        .read()
                        .same_relation_size(&table.statistics_maintenance.read())
                {
                    self.engine.invalidate_relation_measurement(&table);
                }
            }
        }
        self.committed = true;
    }
}

impl Drop for CatalogReload<'_> {
    fn drop(&mut self) {
        if self.committed {
            return;
        }
        let engine = self.engine;
        if let Some(tables) = &self.tables {
            tables.restore();
        }
        engine.durable.restore(&self.durable);
        for (channel, seen) in [
            &engine.epochs.table_catalog,
            &engine.epochs.table_data,
            &engine.epochs.catalog_registry,
        ]
        .into_iter()
        .zip(self.seen)
        {
            channel.seen.store(seen, Ordering::Release);
        }
        // Partly rebound physical stores remain unqualified until the next complete refresh.
        *engine.epochs.storage_cache_revisions.lock() = None;
        *engine.epochs.seen_storage_read_view.lock() = None;
        engine.clear_regtype_output_cache();
        engine.clear_bayesian_params_cache();
        engine.clear_sql_statement_cache();
    }
}

impl Engine {
    /// The invoking statement or transaction owns admission; all selected catalog reloads publish together or retain their original logical roots and membership.
    pub(super) fn reload_catalog_snapshot(
        &self,
        table_epoch: Option<u64>,
        registry_epoch: Option<u64>,
    ) -> StorageBackendResult<()> {
        self.reload_catalog_on_view(table_epoch, registry_epoch, CatalogSource::Snapshot(None))
    }

    pub(super) fn reload_catalog_on_view(
        &self,
        table_epoch: Option<u64>,
        registry_epoch: Option<u64>,
        source: CatalogSource<'_>,
    ) -> StorageBackendResult<()> {
        let reload = CatalogReload::begin(self)?;
        if let (Some(_), Some(catalog)) = (registry_epoch, &self.storage.catalog) {
            self.restore_extensions(catalog.as_ref())?;
            self.clear_persistent_table_bindings_for_catalog_reload();
        }
        if let Some(epoch) = table_epoch {
            self.reload_table_catalog(epoch)?;
            self.synchronize_partition_identity_watermarks()?;
        }
        if let Some(epoch) = registry_epoch {
            self.reload_catalog_registries(epoch)?;
        }
        if let (CatalogSource::Snapshot(Some(view)), Some(tables), Some(catalog)) =
            (&source, &reload.tables, &self.storage.catalog)
        {
            for (name, prior) in tables.tables() {
                let table = self.storage.tables.read().get(name).cloned();
                if let Some(table) = table {
                    table.inherit_document_count(prior, catalog.as_ref(), view)?;
                }
            }
        }
        reload.commit(source);
        Ok(())
    }
}
