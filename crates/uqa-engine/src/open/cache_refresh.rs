//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Refresh only the dependencies changed in a pinned durable snapshot.

use std::collections::{BTreeMap, BTreeSet};
use std::sync::atomic::Ordering;

use uqa_storage::{CatalogCacheRevisions, StorageBackendError, StorageBackendResult};

use super::Engine;
use crate::statistics::StatisticsRevision;
use uqa_storage::key_value::KeyValueReadRevision;

fn changed_names(
    previous: &BTreeMap<String, u64>,
    current: &BTreeMap<String, u64>,
) -> BTreeSet<String> {
    previous
        .keys()
        .chain(current.keys())
        .filter(|name| previous.get(*name) != current.get(*name))
        .cloned()
        .collect()
}

fn observed_table_data(
    name: &str,
    current: &CatalogCacheRevisions,
    previous_view: Option<&uqa_storage::key_value::KeyValueReadRevision>,
) -> bool {
    let Some(view) = previous_view else {
        return false;
    };
    let Some(&(database, sequence)) = current.table_data_commits.get(name) else {
        return false;
    };
    // A private generation reverting to committed data can represent undo. An
    // adopted committed view, on the other hand, already includes the session's
    // writes even when it has not yet observed their generation tokens.
    view.includes_commit(database, sequence)
        && (!view.has_private_changes()
            || current.table_data.get(name).is_some_and(|generation| {
                CatalogCacheRevisions::is_private_generation(*generation)
            }))
}

impl Engine {
    /// The successful statement boundary certifies that Engine's adapters finished applying their private definitions. Record only the exact current view and only while its committed base is already observed; the next command still detects external commits and undo.
    pub(crate) fn retain_completed_statement_catalog(&self) {
        if !self.epochs.table_catalog.dirty.load(Ordering::Acquire)
            && !self.epochs.catalog_registry.dirty.load(Ordering::Acquire)
        {
            return;
        }
        let Some(backend) = self.storage.backend.as_ref().filter(|backend| {
            backend.transaction_model().is_versioned() && backend.in_transaction()
        }) else {
            return;
        };
        let Ok(Some(current)) = backend.read_view_revision() else {
            return;
        };
        let mut seen = self.epochs.seen_storage_read_view.lock();
        if seen.as_ref().is_some_and(|previous| {
            current.same_committed_catalog_state(previous, backend.tuple_version_marks())
        }) {
            *seen = Some(current);
        }
    }

    /// After this session's own data commit, keep its table caches when that commit is the only one since the view they reflect. Its writes already maintained them, so the next statement need not rebuild them as it must after another writer. Any other commit, or a catalog, registry, graph or schema revision change, leaves the observed state behind for the ordinary refresh. A catalog that reports no cache revisions, before as after, relies on the caller, which adopts only a commit whose dirty state shows data changes alone. A failure to observe the committed view has the same effect as another commit: the next statement's refresh reads it again and reports any persistent error.
    pub(crate) fn adopt_own_commit_revisions(&self) {
        self.adopt_own_transaction_revisions(false);
    }

    /// Retain definitions maintained by a completed Engine DDL transaction only when its commit alone follows the cached committed base. The ordinary refresh still handles an intervening peer commit, unknown history or failed observation.
    pub(crate) fn adopt_own_catalog_commit_revisions(&self) {
        self.adopt_own_transaction_revisions(true);
    }

    fn adopt_own_transaction_revisions(&self, retain_definitions: bool) {
        let Some(backend) = self.storage.backend.as_ref() else {
            return;
        };
        let Some(catalog) = self.storage.catalog.as_ref() else {
            return;
        };
        let previous_view = self.epochs.seen_storage_read_view.lock().clone();
        let Some(previous_view) = previous_view else {
            return;
        };
        if backend.in_transaction() {
            return;
        }
        // Observed before the view: a sibling that publishes later remains unobserved.
        let data_epoch = self.epochs.table_data.published.load(Ordering::Acquire);
        let catalog_epoch = self.epochs.table_catalog.published.load(Ordering::Acquire);
        let registry_epoch = self
            .epochs
            .catalog_registry
            .published
            .load(Ordering::Acquire);
        if !retain_definitions {
            if let Ok(Some(committed)) = backend.committed_data_revision() {
                if committed.follows_catalog_view(&previous_view, backend.tuple_version_marks()) {
                    // The provider certified that this exact commit preserved definitions. Its receipt identifies the row changes already observed even though the generation baseline can lag behind.
                    self.adopt_committed_view(
                        committed.revision,
                        Some(committed.change_version),
                        data_epoch,
                    );
                    return;
                }
            }
        }
        let publication = backend.completed_publication();
        let previous = self.epochs.storage_cache_revisions.lock().clone();
        // A versioned session's pinned view reports its own change version, which costs no further read of the latest commit. Any other session asks the monitor first: inside its read transaction the monitor could wait behind a writer that waits for this reader.
        let pinned_version = backend.transaction_model().is_versioned();
        let before = if pinned_version {
            None
        } else {
            match backend.catalog_change_version() {
                Ok(version) => Some(version),
                Err(_) => return,
            }
        };
        if backend.begin_read_transaction().is_err() {
            return;
        }
        let observed = before
            .map_or_else(|| backend.catalog_change_version(), Ok)
            .and_then(|version| {
                Ok((
                    version,
                    backend.read_view_revision()?,
                    catalog.cache_revisions()?,
                ))
            });
        if backend.rollback_transaction().is_err() {
            return;
        }
        let Ok((version, Some(view), current)) = observed else {
            return;
        };
        if !view.follows_own_catalog_commit(
            &previous_view,
            publication,
            backend.tuple_version_marks(),
        ) {
            return;
        }
        match (&previous, &current) {
            (Some(previous), Some(current)) => {
                if !retain_definitions
                    && (current.table_catalog != previous.table_catalog
                        || current.registries != previous.registries
                        || current.graphs != previous.graphs
                        || current.storage_schema != previous.storage_schema)
                {
                    return;
                }
            }
            (None, None) => {}
            _ => return,
        }
        *self.epochs.storage_cache_revisions.lock() = current;
        self.adopt_committed_view(view, version, data_epoch);
        if retain_definitions {
            self.epochs
                .table_catalog
                .seen
                .store(catalog_epoch, Ordering::Release);
            self.epochs
                .catalog_registry
                .seen
                .store(registry_epoch, Ordering::Release);
        } else {
            self.invalidate_prepared_plans();
        }
    }

    fn adopt_committed_view(
        &self,
        view: uqa_storage::key_value::KeyValueReadRevision,
        version: Option<u64>,
        data_epoch: u64,
    ) {
        self.observe_read_view(Some(view), version);
        self.epochs
            .table_data
            .seen
            .store(data_epoch, Ordering::Release);
        // This is exactly the commit whose mutations the session already applied. Definition publishers delivered their own dependency invalidations.
        self.clear_bayesian_params_cache();
    }

    /// A receipt for the only intervening logical commit identifies the
    /// affected table even on providers without per-table cache generations.
    /// Load the values from the reader's pinned catalog, never from the writer.
    pub(super) fn refresh_published_statistics(
        &self,
        views: Option<(&KeyValueReadRevision, &KeyValueReadRevision)>,
        [tables, data, registries]: [u64; 3],
        before_refresh: &mut impl FnMut(),
    ) -> StorageBackendResult<bool> {
        let (Some((current, previous)), Some(backend), Some(catalog)) =
            (views, &self.storage.backend, &self.storage.catalog)
        else {
            return Ok(false);
        };
        if self.epochs.table_catalog.seen.load(Ordering::Acquire) != tables
            || self.epochs.catalog_registry.seen.load(Ordering::Acquire) != registries
        {
            return Ok(false);
        }
        let Some(publication) = self.statistics.publication.lock().clone() else {
            return Ok(false);
        };
        let marks = backend.tuple_version_marks();
        if current.has_private_changes()
            || previous.has_private_changes()
            || !publication.commit.follows_catalog_view(previous, marks)
            || !current.same_committed_catalog_state(&publication.commit.revision, marks)
        {
            return Ok(false);
        }
        let name = &publication.target.name;
        let relation = uqa_storage::RelationIdentity::from_legacy_name(name)
            .map_err(StorageBackendError::Other)?;
        let Some(table) = self.storage.tables.read().get(&relation).cloned() else {
            return Ok(false);
        };
        if table.object_id() != publication.target.object_id {
            return Ok(false);
        }
        before_refresh();
        let revision = StatisticsRevision::Publication(publication.commit.revision);
        self.refresh_column_statistics(catalog.as_ref(), name, &table, Some(revision))?;
        self.refresh_relation_statistics(catalog.as_ref(), name, &table)?;
        self.epochs.table_data.seen.store(data, Ordering::Release);
        self.invalidate_optimized_sql_plans();
        self.clear_bayesian_params_cache();
        self.invalidate_prepared_plans();
        Ok(true)
    }

    pub(super) fn refresh_column_statistics(
        &self,
        catalog: &dyn uqa_storage::CatalogFacade,
        name: &str,
        table: &crate::TableState,
        generation: Option<StatisticsRevision>,
    ) -> StorageBackendResult<()> {
        let object_id = table.object_id();
        let load = || Self::load_column_stats_from_catalog(catalog, name, object_id);
        // Only a known committed generation can share a payload with peers.
        let stats = match generation {
            Some(revision) => self
                .statistics
                .statistics_snapshots
                .load(name, object_id, revision, load)?,
            None => std::sync::Arc::new(load()?),
        };
        table.column_stats.restore(&stats.into());
        *table.column_stats_loaded.write() = true;
        Ok(())
    }

    /// An epoch may be published after the physical commit was already seen.
    /// Reconcile against the durable generations rather than decoding again.
    pub(super) fn refresh_tracked_storage_snapshot(&self) -> StorageBackendResult<bool> {
        if self.epochs.storage_cache_revisions.lock().is_none() {
            return Ok(false);
        }
        let Some(backend) = self.storage.backend.as_ref() else {
            return Ok(false);
        };
        let _statement = self.lock_statement_gate();
        let _refresh = self.epochs.external_commit_refresh.lock();
        if backend.in_transaction() {
            return Ok(false);
        }
        backend.begin_read_transaction()?;
        let result = self.refresh_pinned_transaction_snapshot();
        let cleanup = backend.rollback_transaction();
        match (result, cleanup) {
            (Ok(()), Ok(())) => Ok(true),
            (Err(error), Ok(())) | (Ok(()), Err(error)) => Err(error),
            (Err(error), Err(cleanup)) => Err(StorageBackendError::Other(format!(
                "cache refresh failed: {error}; snapshot cleanup failed: {cleanup}"
            ))),
        }
    }

    pub(super) fn refresh_tracked_pinned_snapshot(
        &self,
        catalog_epoch: u64,
        data_epoch: u64,
        registry_epoch: u64,
        committed_unchanged: bool,
        previous_view: Option<&uqa_storage::key_value::KeyValueReadRevision>,
        before_refresh: &mut impl FnMut(),
    ) -> StorageBackendResult<bool> {
        let Some(catalog) = self.storage.catalog.as_ref() else {
            return Ok(false);
        };
        #[cfg(test)]
        super::PINNED_REVISION_SCANS.set(super::PINNED_REVISION_SCANS.get() + 1);
        let Some(current) = catalog.cache_revisions()? else {
            return Ok(false);
        };
        let previous = self.epochs.storage_cache_revisions.lock().clone();
        if previous.as_ref() != Some(&current) {
            before_refresh();
        }
        let catalog_changed = previous.as_ref().is_none_or(|previous| {
            previous.table_catalog != current.table_catalog
                || previous.storage_schema != current.storage_schema
        });
        let registries_changed = catalog_changed
            || previous
                .as_ref()
                .is_none_or(|previous| previous.registries != current.registries);
        if registries_changed {
            self.reload_catalog_snapshot(
                catalog_changed.then_some(catalog_epoch),
                Some(registry_epoch),
            )?;
        } else if let Some(graphs) = current.graphs.as_ref() {
            let changed = self.refresh_graph_handles(
                catalog.as_ref(),
                previous
                    .as_ref()
                    .and_then(|previous| previous.graphs.as_ref()),
                graphs,
            )?;
            if !changed.is_empty() {
                // Graph namespaces and AGE label relations also appear in
                // regnamespace/regclass output, independently of SQL DDL.
                self.clear_regtype_output_cache();
            }
            self.restore_path_indexes(Some(&changed))?;
        }
        // Physical indexes and analyzer bindings belong to the same committed revision. Restore changed registries before reopening data stores, so an old cached binding never meets newly committed occurrence metadata.
        if !catalog_changed {
            if let Some(previous) = previous.as_ref() {
                self.refresh_changed_table_caches(
                    previous,
                    &current,
                    committed_unchanged,
                    previous_view,
                )?;
            }
        }
        // Generations become observed only after every dependent cache was
        // restored successfully. An error leaves the snapshot eligible to retry.
        self.epochs
            .table_catalog
            .seen
            .store(catalog_epoch, Ordering::Release);
        self.epochs
            .table_data
            .seen
            .store(data_epoch, Ordering::Release);
        self.epochs
            .catalog_registry
            .seen
            .store(registry_epoch, Ordering::Release);
        if previous.as_ref() != Some(&current) {
            if catalog_changed || registries_changed {
                self.clear_sql_statement_cache();
            } else {
                self.invalidate_optimized_sql_plans();
            }
            self.clear_bayesian_params_cache();
            self.invalidate_prepared_plans();
        }
        *self.epochs.storage_cache_revisions.lock() = Some(current);
        Ok(true)
    }

    /// `committed_unchanged` reports that the committed state is the one the caches were last refreshed from, so a private generation is this transaction's own change, which its writes already applied to the caches. A rollback restores the committed generation, which differs from the private one and refreshes the table.
    fn refresh_changed_table_caches(
        &self,
        previous: &CatalogCacheRevisions,
        current: &CatalogCacheRevisions,
        committed_unchanged: bool,
        previous_view: Option<&uqa_storage::key_value::KeyValueReadRevision>,
    ) -> StorageBackendResult<()> {
        let foreign = |previous: &BTreeMap<String, u64>, current: &BTreeMap<String, u64>| {
            let mut names = changed_names(previous, current);
            if committed_unchanged {
                names.retain(|name| {
                    !current.get(name).is_some_and(|generation| {
                        CatalogCacheRevisions::is_private_generation(*generation)
                    })
                });
            }
            names
        };
        let mut data = foreign(&previous.table_data, &current.table_data);
        // Own commit adoption can leave the generation baseline behind. Compare
        // the table's actual last committed change with the view the caches
        // reflect, rather than mistaking our own older commit for a peer write.
        data.retain(|name| !observed_table_data(name, current, previous_view));
        let statistics = foreign(&previous.column_statistics, &current.column_statistics);
        let maintenance = changed_names(
            &previous.statistics_maintenance,
            &current.statistics_maintenance,
        );
        let names = data
            .iter()
            .chain(&statistics)
            .chain(&maintenance)
            .cloned()
            .collect::<BTreeSet<_>>();
        let catalog = self
            .storage
            .catalog
            .as_ref()
            .expect("tracked persistent catalog");
        let private_snapshot = self
            .storage
            .backend
            .as_ref()
            .map(|backend| backend.transaction_has_written())
            .transpose()?
            .unwrap_or(false);
        let mut partition_watermarks_changed = false;
        for name in names {
            let relation = uqa_storage::RelationIdentity::from_legacy_name(&name)
                .map_err(StorageBackendError::Other)?;
            let table = self.storage.tables.read().get(&relation).cloned();
            let Some(table) = table else {
                continue;
            };
            if table.persistence == uqa_sql::ast::RelationPersistence::Temporary {
                continue;
            }
            if data.contains(&name) {
                self.rebind_persistent_table_stores(&name, &table)?;
                self.refresh_table_next_id(&name, &table)?;
                table.doc_count_dirty.store(true, Ordering::Release);
                let hierarchy = table.hierarchy.read();
                partition_watermarks_changed |= (hierarchy.partition_spec.is_some()
                    || hierarchy.is_partition())
                    && table.columns.read().iter().any(|column| {
                        column
                            .auto_increment
                            .as_ref()
                            .is_some_and(uqa_sql::ast::AutoIncrement::is_legacy)
                    });
            }
            if statistics.contains(&name) {
                let generation = (!private_snapshot).then(|| {
                    current
                        .column_statistics
                        .get(&name)
                        .copied()
                        .unwrap_or_default()
                });
                self.refresh_column_statistics(
                    catalog.as_ref(),
                    &name,
                    &table,
                    generation.map(StatisticsRevision::Generation),
                )?;
            }
            self.refresh_relation_statistics(catalog.as_ref(), &name, &table)?;
        }
        if partition_watermarks_changed {
            self.synchronize_partition_identity_watermarks()?;
        }
        Ok(())
    }
}
