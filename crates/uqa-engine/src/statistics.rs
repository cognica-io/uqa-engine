//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Durable automatic-statistics scheduling, independent of query planning.

mod cache;
mod coordinator;
pub(crate) use coordinator::{shared_statistics, StatisticsCoordinator};
pub(crate) use uqa_planner::stored_column_statistics::limits as value_size;
mod worker;
pub(crate) use cache::StatisticsSnapshots;

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use uqa_storage::{StorageBackendError, StorageBackendResult};

use crate::{Engine, TableState};

pub(crate) use uqa_storage::statistics_maintenance::StatisticsMaintenance as MaintenanceState;

impl TableState {
    pub(crate) fn analyze_policy(&self) -> uqa_storage::statistics_maintenance::AnalyzePolicy {
        let options = self.storage_options.read();
        uqa_storage::statistics_maintenance::AnalyzePolicy {
            enabled: options.enabled(),
            threshold: options.threshold(),
            scale_factor: options.scale_factor(),
        }
    }
}

/// The table identity and policy at the end of a write transaction. Only the
/// change travels with a prepared writer. Its base belongs to the transaction
/// that will publish the rows, possibly after other writers have committed.
#[derive(serde::Serialize, serde::Deserialize)]
pub(crate) struct StatisticsDelta {
    name: String,
    object_id: [u8; 16],
    modified_rows: u64,
    previous_rows: Option<u64>,
    policy: uqa_storage::statistics_maintenance::AnalyzePolicy,
}

impl StatisticsDelta {
    fn new(name: String, table: &TableState, modified_rows: u64) -> Self {
        Self {
            name,
            object_id: table.object_id(),
            modified_rows,
            previous_rows: table
                .column_stats
                .read()
                .values()
                .next()
                .map(|stats| stats.row_count),
            policy: table.analyze_policy(),
        }
    }

    pub(crate) fn capture(engine: &Engine, changes: &StatisticsChanges) -> Vec<Self> {
        if changes.is_empty() {
            return Vec::new();
        }
        engine
            .storage
            .tables
            .read()
            .iter()
            .filter_map(|(relation, table)| {
                let count = changes.get(&table.object_id())?.modified_rows?;
                Some(Self::new(relation.qualified_name(), table, count))
            })
            .collect()
    }

    pub(crate) fn publish(
        &self,
        catalog: &dyn uqa_storage::CatalogFacade,
        now: u64,
    ) -> StorageBackendResult<bool> {
        let mut state = MaintenanceState::load_for(catalog, &self.name, self.object_id)?;
        let schedule =
            self.modified_rows != 0 && !state.defers_with(self.policy, self.modified_rows);
        state.record_changes(self.object_id, self.modified_rows, self.previous_rows, now)?;
        state.save(catalog, &self.name)?;
        Ok(schedule)
    }
}

type SampledDataGenerations = Arc<[(String, Option<u64>)]>;

#[derive(Clone, Default)]
pub(crate) struct StatisticsChange {
    /// A descriptor or heap rewrite invalidates the old sample with zero modified rows. No pending update leaves the published sample intact.
    modified_rows: Option<u64>,
    reset: bool,
    /// Data generations observed before the sample entered its publication transaction.
    sampled_generations: Option<SampledDataGenerations>,
}

impl StatisticsChange {
    fn record(&mut self, rows: u64) {
        self.modified_rows = Some(self.modified_rows.unwrap_or_default().saturating_add(rows));
    }

    /// A generation change is evidence of an uncounted write only when there is no delta after the sample. The same transaction's writes change the data generation too.
    fn sample_without_writes(&self) -> Option<&SampledDataGenerations> {
        if self.modified_rows.is_none() {
            self.sampled_generations.as_ref()
        } else {
            None
        }
    }
}

impl uqa_core::memory::ObserveAllocations for StatisticsChange {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut uqa_core::memory::AllocationObserver<'a, '_>,
    ) -> Result<(), uqa_core::ValueRetentionError> {
        observer.child(&self.sampled_generations)
    }
}

/// A relation may be renamed and its old name reused before a statement or savepoint commits.
pub(crate) type StatisticsChanges = BTreeMap<[u8; 16], StatisticsChange>;

/// Process-local health of the database's automatic statistics worker.
/// A failed refresh retains its durable pending state and is retried.
#[derive(Clone, Debug, Default)]
pub struct AutomaticStatisticsStatus {
    pub running: bool,
    pub completed: u64,
    pub last_error: Option<String>,
}

#[derive(Default)]
pub(crate) struct AutomaticStatistics {
    clients: AtomicUsize,
    control: Mutex<Option<StatisticsWorker>>,
    status: Mutex<AutomaticStatisticsStatus>,
}

struct StatisticsWorker {
    sender: mpsc::SyncSender<()>,
    cancellation: uqa_core::CancellationToken,
    thread: std::thread::JoinHandle<()>,
}

pub(crate) fn now_ms() -> u64 {
    SystemTime::now()
        .duration_since(UNIX_EPOCH)
        .map_or(0, |duration| {
            u64::try_from(duration.as_millis()).unwrap_or(u64::MAX)
        })
}

impl Engine {
    pub(crate) fn measured_relation_size(
        &self,
        table: &str,
    ) -> Result<Option<MaintenanceState>, uqa_sql::SQLError> {
        let failure =
            |error| uqa_execution::storage_errors::storage_error("read relation sample", &error);
        let Some(name) = self.try_resolve_query_table_name(table).map_err(failure)? else {
            return Ok(None);
        };
        let Some(state) = self.try_query_table(&name).map_err(failure)? else {
            return Ok(None);
        };
        if let Some(catalog) = self
            .storage
            .catalog
            .as_deref()
            .filter(|_| state.persistence != uqa_sql::ast::RelationPersistence::Temporary)
        {
            return MaintenanceState::load_for(catalog, &name, state.object_id())
                .map(Some)
                .map_err(failure);
        }
        let population = state.statistics_maintenance.read().clone();
        Ok(Some(population))
    }

    pub(crate) fn heap_population_pages(
        &self,
        state: &TableState,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<u32> {
        u32::try_from(self.table_heap_blocks(state, control)?)
            .map_err(|error| StorageBackendError::backend("heap relation pages", error))
    }

    /// Publish a measured heap population independently of column statistics and the automatic analysis schedule.
    pub(crate) fn record_relation_population(
        &self,
        name: &str,
        state: &TableState,
        rows: u64,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<()> {
        let pages = self.heap_population_pages(state, control)?;
        let object = state.object_id();
        if let Some(catalog) = self
            .storage
            .catalog
            .as_deref()
            .filter(|_| state.persistence != uqa_sql::ast::RelationPersistence::Temporary)
        {
            let mut maintenance = MaintenanceState::load_for(catalog, name, object)?;
            maintenance.record_relation_size(object, rows, pages);
            maintenance.save(catalog, name)?;
            *state.statistics_maintenance.write_with_control(control)? = maintenance;
        } else {
            state
                .statistics_maintenance
                .write_with_control(control)?
                .record_relation_size(object, rows, pages);
        }
        Ok(())
    }

    pub fn automatic_statistics_status(&self) -> AutomaticStatisticsStatus {
        self.statistics.automatic_statistics.status.lock().clone()
    }

    pub fn automatic_diskann_maintenance_status(&self) -> crate::DiskANNMaintenanceStatus {
        self.statistics.diskann.lock().clone()
    }

    /// Database-shared, process-local rebuild thresholds for future maintenance admissions.
    pub fn diskann_rebuild_policy(&self) -> crate::DiskANNRebuildPolicy {
        *self.statistics.diskann_policy.lock()
    }

    /// Revisit pending changes under this policy at the next maintenance poll. Current builds retain their admitted policy and resource limits; this setting is not persisted.
    pub fn set_diskann_rebuild_policy(&self, policy: crate::DiskANNRebuildPolicy) {
        *self.statistics.diskann_policy.lock() = policy;
        self.start_automatic_statistics();
    }

    pub(crate) fn record_statistics_change(
        &self,
        table: &TableState,
        modified_rows: u64,
    ) -> StorageBackendResult<()> {
        if self.storage.catalog.is_none()
            || table.persistence == uqa_sql::ast::RelationPersistence::Temporary
        {
            let previous_rows = table
                .column_stats
                .read()
                .values()
                .next()
                .map(|stats| stats.row_count);
            return table.statistics_maintenance.write().record_changes(
                table.object_id(),
                modified_rows,
                previous_rows,
                now_ms(),
            );
        }
        let mut stack = self.session.transactions.lock();
        if let Some(frame) = stack.last_mut() {
            let change = frame
                .statistics_changes
                .entry(table.object_id())
                .or_default();
            change.record(modified_rows);
            return Ok(());
        }
        drop(stack);
        let changes = BTreeMap::from([(
            table.object_id(),
            StatisticsChange {
                modified_rows: Some(modified_rows),
                ..StatisticsChange::default()
            },
        )]);
        if self.persist_statistics_changes(&changes)? {
            self.start_automatic_statistics();
        }
        Ok(())
    }

    /// Each committing frame publishes one delta per table along with the rows.
    /// Report a change in scheduling eligibility to the post-commit owner.
    pub(crate) fn persist_statistics_changes(
        &self,
        changes: &StatisticsChanges,
    ) -> StorageBackendResult<bool> {
        if changes.is_empty() {
            return Ok(false);
        }
        let mut schedule = false;
        let Some(catalog) = self.storage.catalog.as_deref() else {
            return Ok(false);
        };
        let now = now_ms();
        let revisions = if changes
            .values()
            .any(|change| change.sample_without_writes().is_some())
        {
            catalog.cache_revisions()?
        } else {
            None
        };
        let tables = self.storage.tables.read();
        // Resolve the durable key from the final catalog, after all renames, drops and savepoints.
        for (relation, table) in tables.iter() {
            let object_id = table.object_id();
            let Some(change) = changes.get(&object_id) else {
                continue;
            };
            let Some(modified_rows) = change.modified_rows else {
                let Some(sampled) = &change.sampled_generations else {
                    continue;
                };
                let stale_sample = revisions.as_ref().is_none_or(|current| {
                    sampled.iter().any(|(member, generation)| {
                        current.table_data.get(member).copied() != *generation
                    })
                });
                if !stale_sample {
                    continue;
                }
                let name = &relation.qualified_name();
                let mut state = MaintenanceState::load_for(catalog, name, object_id)?;
                if !state.dirty() {
                    state.record_changes(object_id, 1, None, now)?;
                    state.save(catalog, name)?;
                    *table.column_stats_dirty.write() = true;
                    schedule = true;
                }
                continue;
            };
            schedule |= StatisticsDelta::new(relation.qualified_name(), table, modified_rows)
                .publish(catalog, now)?;
        }
        Ok(schedule)
    }

    /// The commit sequence an analysis that samples now reads at, for the record it writes. `None` where commits are not numbered, and in a transaction that reads its data at an earlier fixed snapshot than its storage view.
    pub(crate) fn statistics_sample_sequence(&self) -> Option<u64> {
        let backend = self.storage.backend.as_ref()?;
        if !backend.transaction_model().is_versioned()
            || self.current_transaction_uses_fixed_snapshot()
        {
            return None;
        }
        backend.change_version().ok().flatten()
    }

    pub(crate) fn merge_statistics_changes(
        into: &mut StatisticsChanges,
        changes: StatisticsChanges,
    ) {
        for (object, change) in changes {
            let previous = into.entry(object).or_default();
            if change.reset {
                *previous = change;
            } else {
                if let Some(rows) = change.modified_rows {
                    previous.record(rows);
                }
                if change.sampled_generations.is_some() {
                    previous.sampled_generations = change.sampled_generations;
                }
            }
        }
    }

    /// Keep a sample's observation in the same transaction/savepoint state as its staged statistics. Final commit rechecks it under writer preparation, rather than relying on the earlier publication decision.
    pub(crate) fn retain_statistics_sample(
        &self,
        object_id: [u8; 16],
        generations: Option<Vec<(String, Option<u64>)>>,
    ) {
        let Some(generations) = generations else {
            return;
        };
        let mut stack = self.session.transactions.lock();
        let frame = stack
            .last_mut()
            .expect("statistics publication owns a transaction");
        let change = frame.statistics_changes.entry(object_id).or_default();
        change.sampled_generations = Some(generations.into());
    }

    pub(crate) fn clear_pending_statistics_changes(&self, object_id: [u8; 16]) {
        if let Some(frame) = self.session.transactions.lock().last_mut() {
            // A child analysis covers its parent's pending changes only if the child commits. Preserve the parent entry across a child rollback.
            frame.statistics_changes.insert(
                object_id,
                StatisticsChange {
                    modified_rows: None,
                    reset: true,
                    sampled_generations: None,
                },
            );
        }
    }

    pub(crate) fn start_automatic_statistics(&self) {
        let Some(provider) = self.storage.provider.as_ref() else {
            return;
        };
        if self.session.statistics_worker.load(Ordering::Acquire) {
            return;
        }
        let automatic = &self.statistics.automatic_statistics;
        if !self.session.statistics_client.swap(true, Ordering::AcqRel) {
            automatic.clients.fetch_add(1, Ordering::AcqRel);
        }
        let mut control = automatic.control.lock();
        if let Some(worker) = control.as_ref() {
            // Session admission only retains the worker. Sending a liveness
            // probe wakes its wait without advancing the maintenance deadline.
            if !worker.thread.is_finished() {
                return;
            }
            *control = None;
        }
        let (requests, receiver) = mpsc::sync_channel(1);
        let provider = Arc::downgrade(provider);
        let extensions = crate::RuntimeExtensions::shared_from(&self.extensions);
        let manager = Arc::downgrade(&self.row_locks);
        let notification_hub = Arc::downgrade(&self.notification_hub);
        let statistics = Arc::downgrade(&self.statistics);
        let cancellation = uqa_core::CancellationToken::new();
        let worker_cancellation = cancellation.clone();
        match std::thread::Builder::new()
            .name("uqa-maintenance".into())
            .spawn(move || {
                worker::run(
                    &provider,
                    &extensions,
                    &manager,
                    &notification_hub,
                    &statistics,
                    &receiver,
                    &worker_cancellation,
                );
            }) {
            Ok(thread) => {
                *control = Some(StatisticsWorker {
                    sender: requests,
                    cancellation,
                    thread,
                });
            }
            Err(error) => {
                automatic.status.lock().last_error = Some(error.to_string());
            }
        }
    }

    pub(crate) fn release_automatic_statistics_client(&self) {
        if self.session.statistics_client.swap(false, Ordering::AcqRel) {
            let automatic = &self.statistics.automatic_statistics;
            if automatic.clients.fetch_sub(1, Ordering::AcqRel) != 1 {
                return;
            }
            let worker = {
                let mut control = automatic.control.lock();
                if automatic.clients.load(Ordering::Acquire) != 0 {
                    return;
                }
                control.take()
            };
            if let Some(worker) = worker {
                worker.cancellation.cancel();
                let _ = worker.sender.try_send(());
                // A callback on this worker can release the final client. In
                // that case the cancellation above retires this worker when
                // its current stack unwinds. Other threads wait for the
                // maintenance connection to close before provider reopen.
                if worker.thread.thread().id() != std::thread::current().id()
                    && worker.thread.join().is_err()
                {
                    automatic.status.lock().last_error =
                        Some("automatic statistics worker panicked".into());
                }
            }
        }
    }
}
