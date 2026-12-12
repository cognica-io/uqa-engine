//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish the selected table and its scan state while an ANALYZE command owns the session.

use super::super::activity::SessionProgress;
use crate::{Engine, TableState};
use uqa_execution::{
    catalog::activity::CommandProgress,
    maintenance::analyze::values::{AnalyzeSource, RelationSample, SampleProgress},
};
use uqa_sql::catalog::backend_progress::{
    analyze::{Parameter, Phase},
    ProgressCommand,
};
use uqa_storage::{read_control::StorageReadControl, StorageBackendResult};

pub(super) struct AnalyzeCommand<'a> {
    engine: &'a Engine,
    progress: Option<SessionProgress<'a>>,
    pub(super) started: std::time::Instant,
    pub(super) reads: &'a StorageReadControl,
}

impl<'a> AnalyzeCommand<'a> {
    pub(super) fn begin(
        engine: &'a Engine,
        table: &TableState,
        reads: &'a StorageReadControl,
    ) -> Self {
        let progress = engine.session.begin_progress(CommandProgress::new(
            ProgressCommand::Analyze,
            table.relation_oids().relation,
        ));
        Self {
            engine,
            progress,
            started: std::time::Instant::now(),
            reads,
        }
    }

    pub(super) fn phase(&self, phase: Phase) {
        self.update(|slots| slots[Parameter::Phase as usize] = phase as i64);
    }

    pub(super) fn inherited_members(&self, parent: &str) -> StorageBackendResult<Vec<String>> {
        self.phase(Phase::AcquireInheritedSampleRows);
        uqa_execution::maintenance::analyze::lock_descendants(
            &self.engine.analyze_execution_context(false),
            parent,
        )
        .map_err(|error| {
            uqa_storage::StorageBackendError::backend("ANALYZE hierarchy locking", error)
        })
    }

    pub(super) fn extended(&self, total: usize, computed: usize) -> Result<(), uqa_sql::SQLError> {
        let count = |value| {
            i64::try_from(value).map_err(|_| {
                uqa_sql::SQLError::Internal("ANALYZE statistics count exceeds bigint".into())
            })
        };
        let (total, computed) = (count(total)?, count(computed)?);
        self.update(|slots| {
            slots[Parameter::Phase as usize] = Phase::ComputeExtendedStatistics as i64;
            slots[Parameter::ExtendedStatisticsTotal as usize] = total;
            slots[Parameter::ExtendedStatisticsComputed as usize] = computed;
        });
        Ok(())
    }

    pub(super) fn children(&self, count: usize) -> StorageBackendResult<()> {
        let count = i64::try_from(count).map_err(|_| {
            uqa_storage::StorageBackendError::Other(
                "ANALYZE child table count exceeds bigint".into(),
            )
        })?;
        self.update(|slots| {
            slots[Parameter::ChildTablesTotal as usize] = count;
            slots[Parameter::ChildTablesDone as usize] = 0;
        });
        Ok(())
    }

    pub(super) fn source(
        &self,
        member: &TableState,
        inherited: bool,
    ) -> StorageBackendResult<AnalyzeSource<'_>> {
        let store = member.document_store.read().snapshot()?;
        let sample = if self.progress.is_some() {
            Some(RelationSample {
                observer: self,
                child: inherited.then(|| member.relation_oids().relation),
                blocks: self.engine.table_heap_blocks(member, self.reads)?,
            })
        } else {
            None
        };
        Ok(AnalyzeSource { store, sample })
    }

    fn update(
        &self,
        change: impl FnOnce(&mut [i64; uqa_sql::catalog::backend_progress::PARAMETER_COUNT]),
    ) {
        if let Some(progress) = &self.progress {
            progress.update(|current| change(&mut current.parameters));
        }
    }
}

impl SampleProgress for AnalyzeCommand<'_> {
    fn begin_relation(&self, child: Option<u32>, blocks: i64) {
        self.update(|slots| {
            slots[Parameter::BlocksTotal as usize] = blocks;
            slots[Parameter::BlocksDone as usize] = 0;
            if let Some(oid) = child {
                slots[Parameter::CurrentChildTable as usize] = i64::from(oid);
            }
        });
    }

    fn visited_blocks(&self, count: i64) {
        self.update(|slots| slots[Parameter::BlocksDone as usize] = count);
    }

    fn end_relation(&self, child: Option<u32>, blocks: i64) {
        self.update(|slots| {
            slots[Parameter::BlocksDone as usize] = blocks;
            if child.is_some() {
                slots[Parameter::ChildTablesDone as usize] += 1;
            }
        });
    }
}
