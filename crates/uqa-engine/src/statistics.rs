//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Durable automatic-statistics scheduling, independent of query planning.

mod cache;
mod coordinator;
pub(crate) use coordinator::{shared_statistics, StatisticsCoordinator, StatisticsPublication};
pub(crate) use uqa_planner::stored_column_statistics::limits as value_size;
mod worker;
pub(crate) use cache::{StatisticsRevision, StatisticsSnapshots};

use std::collections::BTreeMap;
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::{mpsc, Arc};
use std::time::{SystemTime, UNIX_EPOCH};

use parking_lot::Mutex;
use uqa_execution::catalog::index::physical::PhysicalIndexDefinitions;
use uqa_execution::maintenance::analyze::indexes::IndexStorageIdentity;
use uqa_execution::statement::prepared::invalidation::PreparedCatalogChange;
use uqa_planner::{cardinality::BTreeSample, ColumnStatistics};
use uqa_storage::statistics_maintenance::AnalyzedHeap;
use uqa_storage::{StorageBackendError, StorageBackendResult};

use crate::{Engine, TableState};

use uqa_storage::statistics_maintenance::AttributeBytes;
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
    #[serde(default)]
    heap_writes: u64,
    #[serde(default)]
    attribute_bytes: AttributeBytes,
    previous_rows: Option<u64>,
    policy: uqa_storage::statistics_maintenance::AnalyzePolicy,
}

impl StatisticsDelta {
    fn new(
        name: String,
        table: &TableState,
        modified_rows: u64,
        change: &StatisticsChange,
    ) -> Self {
        Self {
            name,
            object_id: table.object_id(),
            modified_rows,
            heap_writes: change.heap_writes,
            attribute_bytes: change.attribute_bytes.clone(),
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
                let change = changes.get(&table.object_id())?;
                Some(Self::new(
                    relation.qualified_name(),
                    table,
                    change.modified_rows?,
                    change,
                ))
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
        state.record_versions(self.heap_writes, &self.attribute_bytes)?;
        state.save(catalog, &self.name)?;
        Ok(schedule)
    }
}

type SampledDataGenerations = Arc<[(String, Option<u64>)]>;

#[derive(Clone, Default)]
pub(crate) struct StatisticsChange {
    /// A descriptor or heap rewrite invalidates the old sample with zero modified rows. No pending update leaves the published sample intact.
    modified_rows: Option<u64>,
    heap_writes: u64,
    attribute_bytes: AttributeBytes,
    /// A physical sample taken in this frame also consumed its ancestors'
    /// versions. The analysis schedule can remain dirty across an index build.
    sampled_heap: bool,
    reset: bool,
    /// Data generations observed before the sample entered its publication transaction.
    sampled_generations: Option<SampledDataGenerations>,
}

impl StatisticsChange {
    fn record(&mut self, rows: u64, heap_writes: u64) {
        self.heap_writes = self.heap_writes.saturating_add(heap_writes);
        self.modified_rows = Some(self.modified_rows.unwrap_or_default().saturating_add(rows));
    }

    fn sample_heap(&mut self) {
        self.heap_writes = 0;
        self.attribute_bytes = AttributeBytes::default();
        self.sampled_heap = true;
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
        observer.child(&self.attribute_bytes)?;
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

/// In-place `pg_class` measurements are scoped to the physical heap. A
/// transactional rewrite, drop or name reuse cannot move them to another heap.
#[derive(Clone, Default)]
pub(crate) struct AnalyzedHeaps(Arc<BTreeMap<[u8; 16], RelationMeasurements>>);

type IndexMeasurement = (u64, Option<BTreeSample>);

#[derive(Clone)]
struct RelationMeasurements {
    heap: AnalyzedHeap,
    indexes: BTreeMap<IndexStorageIdentity, IndexMeasurement>,
}

impl RelationMeasurements {
    fn restore_indexes(
        &self,
        engine: &Engine,
        name: &str,
        table: &TableState,
    ) -> StorageBackendResult<Option<ColumnStatistics>> {
        if self.indexes.is_empty() {
            return Ok(None);
        }
        let previous = table.column_stats.read().clone();
        let physical = engine.physical_index_definitions()?;
        let mut changes = physical
            .analyze_indexes(name)
            .filter_map(|index| {
                let sample = self.indexes.get(&index.storage_identity())?;
                let id = index.identity();
                let current = previous.index_statistics_for(&id)?;
                (*sample != (current.rows, current.btree)).then_some((id, sample))
            })
            .peekable();
        if changes.peek().is_none() {
            return Ok(None);
        }
        let reads = engine.query_retention_control().map_err(|error| {
            StorageBackendError::backend("restore index statistics resources", error)
        })?;
        let mut updates =
            uqa_core::memory::ProductionSmallVec::<[([u8; 16], &IndexMeasurement); 4]>::new(
                reads.production_control(),
            );
        for change in changes {
            updates.push(change).map_err(|error| {
                StorageBackendError::backend(
                    "restore index measurements",
                    uqa_sql::SQLError::from(error),
                )
            })?;
        }
        updates.sort_unstable_by_key(|item| item.0);
        let indexes = previous.index_statistics().map(|(id, value)| {
            let mut index = value.clone();
            if let Ok(position) = updates.binary_search_by_key(id, |item| item.0) {
                (index.rows, index.btree) = *updates[position].1;
            }
            Ok((*id, index))
        });
        previous
            .clone()
            .with_index_statistics(indexes, reads.production_control())
            .map(Some)
            .map_err(|error| StorageBackendError::backend("restore index measurements", error))
    }
}

impl AnalyzedHeaps {
    fn record(
        &mut self,
        name: &str,
        table: &TableState,
        heap: AnalyzedHeap,
        physical: &PhysicalIndexDefinitions,
    ) {
        let samples = Arc::make_mut(&mut self.0)
            .entry(table.storage_generation())
            .or_insert_with(|| RelationMeasurements {
                heap,
                indexes: BTreeMap::new(),
            });
        samples.heap = heap;
        // Savepoint rollback can bring back any earlier file. A replacement's
        // sample must never overwrite the measurements of the original file.
        let columns = table.column_stats.read();
        samples
            .indexes
            .extend(physical.analyze_indexes(name).filter_map(|index| {
                let value = columns.index_statistics_for(&index.identity())?;
                Some((index.storage_identity(), (value.rows, value.btree)))
            }));
    }

    pub(crate) fn retained(stack: &[crate::TransactionFrame]) -> Self {
        stack
            .first()
            .map(|root| root.analyzed_heaps.clone())
            .unwrap_or_default()
    }

    pub(crate) fn is_empty(&self) -> bool {
        self.0.is_empty()
    }

    /// The catalog and table registry now describe the surviving generations.
    /// Restore the heap and surviving index measurements. Distributions
    /// and change counters belong to the restored snapshot.
    pub(crate) fn restore(
        &self,
        engine: &Engine,
        catalog: Option<&dyn uqa_storage::CatalogFacade>,
    ) -> StorageBackendResult<()> {
        if self.is_empty() {
            return Ok(());
        }
        for (relation, table) in engine.storage.tables.read().iter() {
            let Some(sample) = self.0.get(&table.storage_generation()) else {
                continue;
            };
            let id = table.object_id();
            let heap = sample.heap;
            let name = relation.qualified_name();
            let indexes = sample.restore_indexes(engine, &name, table)?;
            if let Some(catalog) = catalog
                .filter(|_| table.persistence != uqa_sql::ast::RelationPersistence::Temporary)
            {
                let mut state = MaintenanceState::load_for(catalog, &name, id)?;
                state.retain_analyzed_heap(id, heap);
                state.save(catalog, &name)?;
                if let Some(stats) = &indexes {
                    Engine::persist_statistics_extensions(catalog, &name, id, stats)?;
                }
                *table.statistics_maintenance.write() = state;
            } else {
                table
                    .statistics_maintenance
                    .write()
                    .retain_analyzed_heap(id, heap);
            }
            if let Some(stats) = indexes {
                *table.column_stats.write() = stats;
            }
        }
        Ok(())
    }
}

#[derive(Clone, Copy)]
enum Publication {
    LocalDefinition,
    CommittedSnapshot,
}

pub(crate) struct SampledTable {
    pub(crate) name: String,
    pub(crate) state: Arc<TableState>,
    pub(crate) population: MaintenanceState,
}

impl Engine {
    pub(crate) fn measured_relation_size(
        &self,
        table: &str,
    ) -> Result<Option<MaintenanceState>, uqa_sql::SQLError> {
        Ok(self.sampled_table(table)?.map(|sample| sample.population))
    }

    /// Resolve a single relation generation for its declaration and last published population.
    pub(crate) fn sampled_table(
        &self,
        table: &str,
    ) -> Result<Option<SampledTable>, uqa_sql::SQLError> {
        let failure =
            |error| uqa_execution::storage_errors::storage_error("read relation sample", &error);
        let Some(name) = self.try_resolve_query_table_name(table).map_err(failure)? else {
            return Ok(None);
        };
        let Some(state) = self.try_query_table(&name).map_err(failure)? else {
            return Ok(None);
        };
        let population = if let Some(catalog) = self
            .storage
            .catalog
            .as_deref()
            .filter(|_| state.persistence != uqa_sql::ast::RelationPersistence::Temporary)
        {
            MaintenanceState::load_for(catalog, &name, state.object_id()).map_err(failure)?
        } else {
            state.statistics_maintenance.read().clone()
        };
        Ok(Some(SampledTable {
            name,
            state,
            population,
        }))
    }

    /// A sample sees the current transaction's heap versions even before
    /// their statistics deltas reach the catalog at commit.
    pub(crate) fn add_pending_heap_writes(
        &self,
        object: [u8; 16],
        target: &mut MaintenanceState,
    ) -> StorageBackendResult<()> {
        let stack = self.session.transactions.lock();
        for change in stack
            .iter()
            .rev()
            .filter_map(|frame| frame.statistics_changes.get(&object))
        {
            target.record_versions(change.heap_writes, &change.attribute_bytes)?;
            if change.sampled_heap {
                break;
            }
        }
        Ok(())
    }

    pub(crate) fn record_local_heap(
        &self,
        maintenance: &mut MaintenanceState,
        table: &TableState,
        stats: &uqa_planner::ColumnStatistics,
        rows: u64,
        visibility: Option<(u32, u32)>,
    ) -> StorageBackendResult<()> {
        let object = table.object_id();
        self.add_pending_heap_writes(object, maintenance)?;
        let layout = uqa_planner::cardinality::HeapLayout::sample(
            &table.columns.snapshot(),
            stats,
            rows,
            maintenance.heap_growth(),
        )
        .map_err(|error| StorageBackendError::backend("sample local heap", error))?;
        maintenance.record_heap_sample(
            object,
            rows,
            layout.pages,
            layout.tail_free,
            visibility.map(|(pages, visible)| layout.visible_pages(pages, visible)),
        );
        Ok(())
    }

    pub(crate) fn invalidate_relation_measurement(&self, table: &TableState) {
        self.mutation_coordinator()
            .invalidate_plan_dependents(PreparedCatalogChange::Relation(
                table.relation_oids().relation,
            ));
    }

    pub(crate) fn refresh_relation_statistics(
        &self,
        catalog: &dyn uqa_storage::CatalogFacade,
        name: &str,
        table: &TableState,
    ) -> StorageBackendResult<()> {
        let next = MaintenanceState::load_for(catalog, name, table.object_id())?;
        let dirty = (table.column_stats.read().is_empty() && !table.columns.read().is_empty())
            || next.invalidates_existing_statistics();
        let control = self
            .query_retention_control()
            .map_err(|error| StorageBackendError::backend("refresh relation statistics", error))?;
        self.update_relation_statistics(
            table,
            &control,
            |_| Ok(next),
            Publication::CommittedSnapshot,
        )?;
        *table.column_stats_dirty.write() = dirty;
        Ok(())
    }

    pub(crate) fn publish_analyzed_statistics(
        &self,
        name: &str,
        table: &TableState,
        next: MaintenanceState,
        sampled_local_heap: bool,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<()> {
        let sample = sampled_local_heap.then(|| next.analyzed_heap()).flatten();
        self.update_relation_statistics(
            table,
            control,
            |_| Ok(next),
            Publication::LocalDefinition,
        )?;
        // A partial index can change size without a change to the heap.
        if let Some(heap) = sample {
            let physical = self.physical_index_definitions()?;
            if let Some(root) = self.session.transactions.lock().first_mut() {
                root.analyzed_heaps.record(name, table, heap, &physical);
            }
        }
        Ok(())
    }

    /// A change in `pg_class` measurements invalidates plans bound to that
    /// relation. Worker scheduling and row modification counters do not.
    fn update_relation_statistics(
        &self,
        table: &TableState,
        control: &uqa_storage::read_control::StorageReadControl,
        apply: impl FnOnce(&MaintenanceState) -> StorageBackendResult<MaintenanceState>,
        publication: Publication,
    ) -> StorageBackendResult<()> {
        {
            let mut current = table.statistics_maintenance.write_with_control(control)?;
            let next = apply(&current)?;
            let changed = !current.same_relation_size(&next);
            *current = next;
            if !changed {
                return Ok(());
            }
        }
        match publication {
            Publication::LocalDefinition => {
                self.mutation_coordinator().note_plan_dependency_change(
                    PreparedCatalogChange::Relation(table.relation_oids().relation),
                );
            }
            Publication::CommittedSnapshot => self.invalidate_relation_measurement(table),
        }
        Ok(())
    }

    /// Publish a measured heap population independently of column statistics and the automatic analysis schedule.
    pub(crate) fn record_relation_population(
        &self,
        name: &str,
        table: &TableState,
        rows: u64,
        visibility: Option<(u32, u32)>,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> StorageBackendResult<()> {
        let stats = table.column_stats.read().clone();
        self.publish_relation_population(name, table, control, |maintenance| {
            self.record_local_heap(maintenance, table, &stats, rows, visibility)
        })
    }

    pub(crate) fn replace_heap_sample(
        &self,
        name: &str,
        table: &TableState,
    ) -> StorageBackendResult<()> {
        let control = self
            .query_retention_control()
            .map_err(|error| StorageBackendError::backend("replace heap statistics", error))?;
        self.publish_relation_population(name, table, &control, |maintenance| {
            maintenance.replace_heap(table.object_id());
            Ok(())
        })
    }

    fn publish_relation_population(
        &self,
        name: &str,
        state: &TableState,
        control: &uqa_storage::read_control::StorageReadControl,
        apply: impl FnOnce(&mut MaintenanceState) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        let object = state.object_id();
        if let Some(catalog) = self
            .storage
            .catalog
            .as_deref()
            .filter(|_| state.persistence != uqa_sql::ast::RelationPersistence::Temporary)
        {
            let mut maintenance = MaintenanceState::load_for(catalog, name, object)?;
            apply(&mut maintenance)?;
            maintenance.save(catalog, name)?;
            self.update_relation_statistics(
                state,
                control,
                |_| Ok(maintenance),
                Publication::LocalDefinition,
            )?;
        } else {
            self.update_relation_statistics(
                state,
                control,
                |current| {
                    let mut next = current.clone();
                    apply(&mut next)?;
                    Ok(next)
                },
                Publication::LocalDefinition,
            )?;
        }
        if let Some(frame) = self.session.transactions.lock().last_mut() {
            frame
                .statistics_changes
                .entry(object)
                .or_default()
                .sample_heap();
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
        version: Option<&[(i16, u64)]>,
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
            let mut maintenance = table.statistics_maintenance.write();
            maintenance.record_changes(
                table.object_id(),
                modified_rows,
                previous_rows,
                now_ms(),
            )?;
            if let Some(widths) = version {
                maintenance.record_version(widths)?;
            }
            return Ok(());
        }
        let record = |change: &mut StatisticsChange| {
            change.record(modified_rows, u64::from(version.is_some()));
            if let Some(widths) = version {
                change.attribute_bytes.record(widths);
            }
        };
        let mut stack = self.session.transactions.lock();
        if let Some(frame) = stack.last_mut() {
            record(
                frame
                    .statistics_changes
                    .entry(table.object_id())
                    .or_default(),
            );
            return Ok(());
        }
        drop(stack);
        let mut change = StatisticsChange::default();
        record(&mut change);
        let changes = BTreeMap::from([(table.object_id(), change)]);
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
            schedule |=
                StatisticsDelta::new(relation.qualified_name(), table, modified_rows, change)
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
                if change.sampled_heap {
                    previous.sample_heap();
                }
                if let Some(rows) = change.modified_rows {
                    previous.record(rows, change.heap_writes);
                    previous.attribute_bytes.extend(&change.attribute_bytes);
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
                    reset: true,
                    sampled_heap: true,
                    ..StatisticsChange::default()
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
