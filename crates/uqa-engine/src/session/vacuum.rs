//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind the heap scan and history collection to the selected relation and its backend status.

use super::activity::SessionProgress;
use crate::{Engine, TableState};
use std::sync::Arc;
use uqa_execution::{
    catalog::activity::CommandProgress,
    maintenance::{
        cluster,
        heap::{HeapRetirementView, HeapVisibility, VacuumHeap, VacuumPopulation, VacuumProgress},
        rewrite,
        scan::ScanProgress,
    },
};
use uqa_sql::{
    ast::RelationPersistence,
    catalog::backend_progress::{
        cluster::Command,
        vacuum::{Parameter, Phase},
        ProgressCommand,
    },
    maintenance::{IndexCleanup, VacuumOptions},
    semantics::parameters::catalog::MAINTENANCE_WORK_MEM_SETTING,
};
use uqa_storage::{
    mvcc::HeapRetirementKeys, read_control::StorageReadControl, PersistentStorageSession,
    StorageBackendError, StorageBackendResult,
};

struct SessionVacuumProgress<'a> {
    activity: SessionProgress<'a>,
    max_dead_tuple_bytes: i64,
}

impl<'a> SessionVacuumProgress<'a> {
    fn begin(
        session: &'a crate::state::SessionContext,
        relation: u32,
        reads: &StorageReadControl,
    ) -> StorageBackendResult<Option<Self>> {
        let max_dead_tuple_bytes = i64::try_from(reads.memory().limit())
            .map_err(|error| StorageBackendError::backend("VACUUM memory allowance", error))?;
        Ok(session
            .begin_progress(CommandProgress::new(ProgressCommand::Vacuum, relation))
            .map(|activity| Self {
                activity,
                max_dead_tuple_bytes,
            }))
    }
}

impl VacuumProgress for SessionVacuumProgress<'_> {
    fn phase(&self, phase: Phase, indexes: i64) {
        self.activity.update(|report| {
            report.parameters[Parameter::Phase as usize] = phase as i64;
            report.parameters[Parameter::IndexesTotal as usize] = indexes;
            report.parameters[Parameter::IndexesProcessed as usize] = 0;
        });
    }

    fn index_cleaned(&self) {
        self.activity
            .update(|report| report.parameters[Parameter::IndexesProcessed as usize] += 1);
    }

    fn dead_items(&self, count: i64, bytes: i64) {
        self.activity.update(|report| {
            report.parameters[Parameter::DeadItemIDs as usize] = count;
            report.parameters[Parameter::DeadTupleBytes as usize] = bytes;
        });
    }

    fn index_vacuum_finished(&self) {
        self.activity.update(|report| {
            report.parameters[Parameter::IndexVacuumCount as usize] += 1;
            report.parameters[Parameter::IndexesTotal as usize] = 0;
            report.parameters[Parameter::IndexesProcessed as usize] = 0;
        });
    }

    fn vacuuming_block(&self, block: u32) {
        self.activity.update(|report| {
            report.parameters[Parameter::HeapBlocksVacuumed as usize] = i64::from(block);
        });
    }

    fn heap_reclaimed(&self) {
        self.activity.update(|report| {
            report.parameters[Parameter::HeapBlocksVacuumed as usize] =
                report.parameters[Parameter::HeapBlocksTotal as usize];
        });
    }
}

impl ScanProgress for SessionVacuumProgress<'_> {
    fn begin_relation(&self, _child: Option<u32>, blocks: i64) {
        self.activity.update(|report| {
            report.parameters[Parameter::Phase as usize] = Phase::ScanHeap as i64;
            report.parameters[Parameter::HeapBlocksTotal as usize] = blocks;
            report.parameters[Parameter::MaxDeadTupleBytes as usize] = self.max_dead_tuple_bytes;
        });
    }

    fn visited_blocks(&self, count: i64) {
        self.activity
            .update(|report| report.parameters[Parameter::HeapBlocksScanned as usize] = count);
        #[cfg(test)]
        tests::observe_scanned_block();
    }

    fn end_relation(&self, _child: Option<u32>, blocks: i64) {
        self.visited_blocks(blocks);
    }
}

impl Engine {
    pub(crate) fn vacuum_heap(
        &self,
        name: &str,
        options: &VacuumOptions,
    ) -> StorageBackendResult<()> {
        if options.full() {
            return self.rewrite_table(name, None);
        }
        let table = self
            .require_table(name)
            .map_err(|error| StorageBackendError::backend("resolve VACUUM relation", error))?;
        let reads = self.maintenance_reads()?;
        let started = std::time::Instant::now();
        let progress =
            SessionVacuumProgress::begin(&self.session, table.relation_oids().relation, &reads)?;
        let population = self.collect_vacuum_heap(
            name,
            &table,
            options.index_cleanup,
            progress
                .as_ref()
                .map(|observer| observer as &dyn VacuumProgress),
            &reads,
        )?;
        self.prepare_storage_maintenance_writer()?;
        let dead = self.reclaim_heap_retirements(&table, &reads)?;
        let rows = population.rows;
        self.record_relation_population(
            name,
            &table,
            rows,
            Some((population.pages, population.visible)),
            &reads,
        )?;
        if self.session.track_counts() {
            use uqa_execution::cumulative::relations::{MaintenanceAction, MaintenanceReport};
            let report = MaintenanceReport::new(started, MaintenanceAction::Vacuum, rows, dead)?;
            self.publish_maintenance_report(&table, Some(report));
        }
        Ok(())
    }

    fn maintenance_reads(&self) -> StorageBackendResult<StorageReadControl> {
        let retained = self
            .query_retention_control()
            .map_err(|error| StorageBackendError::backend("heap maintenance resources", error))?;
        let limit = self
            .session
            .kilobyte_setting_bytes(MAINTENANCE_WORK_MEM_SETTING)
            .map_err(|error| {
                StorageBackendError::backend("heap maintenance memory setting", error)
            })?;
        Ok(retained.with_memory_limit(limit))
    }

    pub(crate) fn cluster_heap(
        &self,
        index: &cluster::Index,
        verbose: bool,
    ) -> StorageBackendResult<()> {
        if verbose {
            self.push_sql_notice(index.scan_notice());
        }
        self.rewrite_table(&index.table, Some(index))
    }

    fn rewrite_table(
        &self,
        name: &str,
        index: Option<&cluster::Index>,
    ) -> StorageBackendResult<()> {
        let table = self
            .require_table(name)
            .map_err(|error| StorageBackendError::backend("resolve rewrite relation", error))?;
        let reads = self.maintenance_reads()?;
        let command = if index.is_some() {
            Command::Cluster
        } else {
            Command::VacuumFull
        };
        let activity = self
            .session
            .begin_progress(rewrite::begin(command, table.relation_oids().relation));
        self.prepare_storage_maintenance_writer()?;
        if let Some(index) = index {
            index
                .mark(&self.index_registry_context())
                .map_err(|error| StorageBackendError::backend("select clustering index", error))?;
        }
        let blocks = self.table_heap_blocks(&table, &reads)?;
        rewrite::rewrite_heap(
            &self.vacuum_execution_context(),
            name,
            blocks,
            &reads,
            index.map(|index| {
                (
                    index,
                    self.constraint_execution_context()
                        .index_expressions()
                        .with_control(reads.production_control()),
                )
            }),
            |event| {
                if let Some(activity) = &activity {
                    activity.update(|report| event.publish(report));
                }
            },
        )
    }

    fn collect_vacuum_heap(
        &self,
        name: &str,
        table: &TableState,
        index_cleanup: IndexCleanup,
        progress: Option<&dyn VacuumProgress>,
        reads: &StorageReadControl,
    ) -> StorageBackendResult<VacuumPopulation> {
        let backend = self
            .storage
            .backend
            .as_deref()
            .filter(|_| table.persistence != RelationPersistence::Temporary);
        let directory = table.tuple_versions.installations();
        // A VACUUM command can already own an older catalog transaction when the relation lock is admitted.
        let session = backend
            .filter(|_| directory.is_some())
            .map(|backend| {
                if backend.transaction_model().is_versioned() {
                    backend.open_controlled_session(reads)
                } else {
                    backend.open_session_with_cancellation(reads.cancellation())
                }
            })
            .transpose()?;
        let collect = || {
            let namespace = table.document_id_namespace();
            let (documents, versions, blocks, visibility) = {
                let gate = self
                    .row_locks
                    .begin_change_snapshot(reads.cancellation())
                    .map_err(|error| {
                        uqa_execution::storage_errors::catalog_read_error(
                            "capture VACUUM heap",
                            error,
                        )
                    })?;
                let blocks = self.table_heap_blocks(table, reads)?;
                let versions = directory
                    .map(|directory| directory.scan_records(namespace, reads))
                    .transpose()?;
                let (documents, retirements) = if let Some(reader) = &session {
                    reader.backend.begin_read_transaction()?;
                    reader.backend.pin_transaction_snapshot()?;
                    let store = vacuum_document_store(reader, name, reads)?;
                    (
                        store.snapshot()?,
                        Some(HeapRetirementView::Catalog {
                            keys: HeapRetirementKeys::for_table(namespace),
                            catalog: Arc::clone(&reader.catalog),
                            history: table.tuple_versions.retirement_history(reads)?,
                        }),
                    )
                } else {
                    let rows = table.document_store.read().snapshot()?;
                    let retirements = directory
                        .map(|_| {
                            table
                                .heap_retirements
                                .read()
                                .capture(reads)
                                .map(HeapRetirementView::Memory)
                        })
                        .transpose()?;
                    (rows, retirements)
                };
                let visibility = retirements
                    .map(|retirements| -> StorageBackendResult<_> {
                        Ok(HeapVisibility {
                            documents: Arc::clone(&documents),
                            retirements,
                            running: gate.running_transactions(reads)?,
                            horizon: gate.heap_removal_horizon(reads)?,
                        })
                    })
                    .transpose()?;
                (documents, versions, blocks, visibility)
            };
            VacuumHeap {
                name,
                blocks,
                namespace,
                versions,
                directory,
                backend,
                visibility: visibility.as_ref(),
                columns: &table.columns.snapshot(),
            }
            .collect(
                documents,
                index_cleanup,
                || self.physical_index_definitions(),
                progress.map(|observer| (observer, blocks)),
                reads,
            )
        };
        let rows = collect();
        if let Some(reader) = session.filter(|reader| reader.backend.in_transaction()) {
            reader.backend.rollback_transaction()?;
        }
        rows
    }
}

fn vacuum_document_store(
    reader: &PersistentStorageSession,
    name: &str,
    reads: &StorageReadControl,
) -> StorageBackendResult<uqa_storage::StorageHandle<dyn uqa_storage::DocumentStore>> {
    let name = reads
        .production_control()
        .copy_text(name)?
        .into_budgeted()
        .expect("storage reads always have a memory budget");
    reader
        .backend
        .document_store_with_control(uqa_storage::StorageName::from_admitted(name)?, reads)
}

#[cfg(test)]
mod tests;
