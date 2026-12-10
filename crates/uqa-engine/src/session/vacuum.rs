//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind the heap scan and history collection to the selected relation and its backend status.

use super::activity::SessionProgress;
use crate::{Engine, TableState};
use uqa_execution::{
    catalog::activity::CommandProgress,
    maintenance::{
        heap::{VacuumHeap, VacuumProgress},
        scan::ScanProgress,
    },
};
use uqa_sql::{
    ast::RelationPersistence,
    catalog::backend_progress::{
        vacuum::{Parameter, Phase},
        ProgressCommand,
    },
    maintenance::IndexCleanup,
    semantics::parameters::catalog::MAINTENANCE_WORK_MEM_SETTING,
};
use uqa_storage::{read_control::StorageReadControl, StorageBackendError, StorageBackendResult};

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
    }

    fn end_relation(&self, _child: Option<u32>, blocks: i64) {
        self.visited_blocks(blocks);
    }
}

impl Engine {
    pub(crate) fn vacuum_heap(
        &self,
        name: &str,
        index_cleanup: IndexCleanup,
    ) -> StorageBackendResult<()> {
        let table = self
            .require_table(name)
            .map_err(|error| StorageBackendError::backend("resolve VACUUM relation", error))?;
        let retained = self
            .query_retention_control()
            .map_err(|error| StorageBackendError::backend("VACUUM resources", error))?;
        let limit = self
            .session
            .kilobyte_setting_bytes(MAINTENANCE_WORK_MEM_SETTING)
            .map_err(|error| StorageBackendError::backend("VACUUM memory setting", error))?;
        let reads = retained.with_memory_limit(limit);
        let progress =
            SessionVacuumProgress::begin(&self.session, table.relation_oids().relation, &reads)?;
        let rows = self.collect_vacuum_heap(
            name,
            &table,
            index_cleanup,
            progress
                .as_ref()
                .map(|observer| observer as &dyn VacuumProgress),
            &reads,
        )?;
        self.prepare_storage_maintenance_writer()?;
        self.record_relation_population(name, &table, rows, &reads)
    }

    fn collect_vacuum_heap(
        &self,
        name: &str,
        table: &TableState,
        index_cleanup: IndexCleanup,
        progress: Option<&dyn VacuumProgress>,
        reads: &StorageReadControl,
    ) -> StorageBackendResult<u64> {
        let namespace = table.document_id_namespace();
        let (documents, versions, blocks) = {
            let _publication = self
                .row_locks
                .begin_change_snapshot(reads.cancellation())
                .map_err(|error| {
                    uqa_execution::storage_errors::catalog_read_error("capture VACUUM heap", error)
                })?;
            let blocks = self.table_heap_blocks(table, reads)?;
            let documents = table.document_store.read().snapshot()?;
            let versions = table
                .tuple_versions
                .installations()
                .map(|directory| directory.scan_records(namespace, reads))
                .transpose()?;
            (documents, versions, blocks)
        };
        VacuumHeap {
            name,
            blocks,
            namespace,
            versions,
            directory: table.tuple_versions.installations(),
            backend: self
                .storage
                .backend
                .as_deref()
                .filter(|_| table.persistence != RelationPersistence::Temporary),
            columns: &table.columns.snapshot(),
        }
        .collect(
            documents,
            index_cleanup,
            || self.physical_index_definitions(),
            progress.map(|observer| (observer, blocks)),
            reads,
        )
    }
}

#[cfg(test)]
mod tests;
