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
    maintenance::scan::{RelationProgress, RelationScan, ScanProgress},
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

struct VacuumProgress<'a>(SessionProgress<'a>);

impl VacuumProgress<'_> {
    fn phase(&self, phase: Phase) {
        self.0
            .update(|report| report.parameters[Parameter::Phase as usize] = phase as i64);
    }
}

impl ScanProgress for VacuumProgress<'_> {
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
            .map(VacuumProgress);
        let sample = match &progress {
            Some(observer) => Some(RelationProgress {
                observer,
                child: None,
                blocks: self.table_heap_blocks(&table, &reads)?,
            }),
            None => None,
        };
        let rows = RelationScan {
            store: table.document_store.read().snapshot()?,
            sample,
        }
        .count_rows(&reads)
        .map_err(|error| StorageBackendError::backend("VACUUM heap scan", error))?;
        if let Some(backend) = self
            .storage
            .backend
            .as_deref()
            .filter(|_| table.persistence != RelationPersistence::Temporary)
        {
            if let Some(progress) = &progress {
                progress.phase(Phase::VacuumHeap);
            }
            let namespace = table.document_id_namespace();
            backend.reclaim_relation_versions(
                name,
                namespace,
                uqa_storage::RelationVersionRange::Documents,
                &reads,
            )?;
            if index_cleanup != IndexCleanup::Off {
                let fields = backend.btree_index_fields(name)?;
                if let Some(progress) = progress.as_ref().filter(|_| !fields.is_empty()) {
                    progress.phase(Phase::CleanUpIndexes);
                }
                for field in &fields {
                    backend.reclaim_relation_versions(
                        name,
                        namespace,
                        uqa_storage::RelationVersionRange::BTreeEntries(field),
                        &reads,
                    )?;
                }
            }
        }
        if let Some(progress) = &progress {
            progress.phase(Phase::FinalCleanup);
        }
        self.prepare_storage_maintenance_writer()?;
        self.record_relation_population(name, &table, rows)
    }
}
