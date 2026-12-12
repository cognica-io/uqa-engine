//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Report work at the index build's actual heap scan, sort and physical publication.

use crate::maintenance::scan::HeapBlockVisits;
use uqa_core::{memory::ProductionControl, DocId, TupleLocation};
use uqa_sql::catalog::access_methods::{AccessMethod, IndexBuildStep};
use uqa_sql::catalog::backend_progress::create_index::{Parameter, Phase};
use uqa_storage::StorageBackendResult;

pub trait IndexBuildProgress {
    /// The physical block extent and the active statement's memory control for tracking visited blocks.
    fn heap_scan(&self, table: &str) -> StorageBackendResult<(i64, ProductionControl<'_>)>;
    fn location(&self, table: &str, id: DocId) -> StorageBackendResult<Option<TupleLocation>>;
    fn report(&self, event: BuildEvent);
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum BuildEvent {
    Phase { phase: Phase, index: i64 },
    Lockers { total: i64, done: i64, pid: i32 },
    Scan { blocks: i64 },
    ValidationHeap { blocks: i64 },
    Visited { blocks: i64 },
    Sort { tuples: i64 },
    Load { tuples: i64 },
    Inserted { tuples: i64 },
    Partitions { total: i64 },
    PartitionDone,
}

impl BuildEvent {
    pub fn publish(
        self,
        record: &mut crate::catalog::activity::CommandProgress,
        method: AccessMethod,
    ) {
        let fields = &mut record.parameters;
        let mut step = None;
        match self {
            Self::Phase { phase, index } => {
                fields[Parameter::LockersTotal as usize..=Parameter::IndexOID as usize].fill(0);
                if matches!(phase, Phase::Build | Phase::ValidateScanIndex) {
                    fields[Parameter::Subphase as usize..].fill(0);
                }
                fields[Parameter::Phase as usize] = phase as i64;
                fields[Parameter::IndexOID as usize] = index;
            }
            Self::Lockers { total, done, pid } => {
                fields[Parameter::LockersTotal as usize] = total;
                fields[Parameter::LockersDone as usize] = done;
                fields[Parameter::CurrentLockerPID as usize] = i64::from(pid);
            }
            Self::ValidationHeap { blocks } => {
                fields[Parameter::BlocksTotal as usize] = blocks;
                fields[Parameter::BlocksDone as usize] = 0;
            }
            Self::Scan { blocks } => {
                fields[Parameter::BlocksTotal as usize] = blocks;
                fields[Parameter::BlocksDone as usize] = 0;
                fields[Parameter::TuplesTotal as usize] = 0;
                fields[Parameter::TuplesDone as usize] = 0;
                step = Some(IndexBuildStep::ScanTable);
            }
            Self::Visited { blocks } => fields[Parameter::BlocksDone as usize] = blocks,
            Self::Sort { tuples } | Self::Load { tuples } => {
                fields[Parameter::BlocksTotal as usize] = 0;
                fields[Parameter::BlocksDone as usize] = 0;
                fields[Parameter::TuplesTotal as usize] = tuples;
                fields[Parameter::TuplesDone as usize] = 0;
                step = Some(if matches!(self, Self::Load { .. }) {
                    IndexBuildStep::LoadTree
                } else {
                    IndexBuildStep::SortLiveTuples
                });
            }
            Self::Inserted { tuples } => fields[Parameter::TuplesDone as usize] = tuples,
            Self::Partitions { total } => fields[Parameter::PartitionsTotal as usize] = total,
            Self::PartitionDone => fields[Parameter::PartitionsDone as usize] += 1,
        }
        if let Some(step) = step {
            fields[Parameter::Phase as usize] = Phase::Build as i64;
            fields[Parameter::Subphase as usize] = method.build_step_number(step).unwrap_or(0);
        }
    }
}

pub struct IndexHeapScan<'a> {
    progress: &'a dyn IndexBuildProgress,
    table: &'a str,
    visited: HeapBlockVisits<'a>,
}

impl<'a> IndexHeapScan<'a> {
    pub fn begin(
        progress: Option<&'a dyn IndexBuildProgress>,
        table: &'a str,
    ) -> StorageBackendResult<Option<Self>> {
        let Some(progress) = progress else {
            return Ok(None);
        };
        let (blocks, control) = progress.heap_scan(table)?;
        progress.report(BuildEvent::Scan { blocks });
        Ok(Some(Self {
            progress,
            table,
            visited: HeapBlockVisits::new(blocks, control),
        }))
    }

    pub fn visit(&mut self, ids: &[DocId]) -> StorageBackendResult<()> {
        if let Some(blocks) = self
            .visited
            .observe(ids, |id| self.progress.location(self.table, id))?
        {
            self.progress.report(BuildEvent::Visited { blocks });
        }
        Ok(())
    }
}
