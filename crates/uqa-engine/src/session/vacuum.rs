//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind the heap scan and history collection to the selected relation and its backend status.

use super::activity::SessionProgress;
use crate::Engine;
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
use uqa_storage::{StorageBackendError, StorageBackendResult};

struct SessionVacuumProgress<'a>(SessionProgress<'a>);

impl VacuumProgress for SessionVacuumProgress<'_> {
    fn phase(&self, phase: Phase) {
        self.0
            .update(|report| report.parameters[Parameter::Phase as usize] = phase as i64);
    }

    fn heap_reclaimed(&self) {
        self.0.update(|report| {
            report.parameters[Parameter::HeapBlocksVacuumed as usize] =
                report.parameters[Parameter::HeapBlocksTotal as usize];
        });
    }
}

impl ScanProgress for SessionVacuumProgress<'_> {
    fn begin_relation(&self, _child: Option<u32>, blocks: i64) {
        self.0.update(|report| {
            report.parameters[Parameter::Phase as usize] = Phase::ScanHeap as i64;
            report.parameters[Parameter::HeapBlocksTotal as usize] = blocks;
        });
    }

    fn visited_blocks(&self, count: i64) {
        self.0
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
        let progress = self
            .session
            .begin_progress(CommandProgress::new(
                ProgressCommand::Vacuum,
                table.relation_oids().relation,
            ))
            .map(SessionVacuumProgress);
        let observation = match progress.as_ref() {
            Some(observer) => Some((
                observer as &dyn VacuumProgress,
                self.table_heap_blocks(&table, &reads)?,
            )),
            None => None,
        };
        let documents = table.document_store.read().snapshot()?;
        let rows = VacuumHeap {
            name,
            namespace: table.document_id_namespace(),
            documents,
            backend: self
                .storage
                .backend
                .as_deref()
                .filter(|_| table.persistence != RelationPersistence::Temporary),
        }
        .collect(index_cleanup, observation, &reads)?;
        self.prepare_storage_maintenance_writer()?;
        self.record_relation_population(name, &table, rows)
    }
}
