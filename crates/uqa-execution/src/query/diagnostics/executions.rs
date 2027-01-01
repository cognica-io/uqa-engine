//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Invocation-owned observations of actual native physical instances.

use super::{io, CapturedDiagnostics, Failure, InvocationDiagnostics};
use crate::{physical::physical_exec_error, ExecResult};
use uqa_core::{
    io_usage::IOUsage,
    memory::{BudgetedMap, BudgetedVec},
};
use uqa_sql::{
    result::explain::{ExplainNodeExecution, IndexProjectionMetrics},
    SQLError,
};
use uqa_storage::read_control::StorageReadControl;

mod cycle;
mod instance;
#[cfg(test)]
mod io_tests;
mod operator;
mod receivers;
mod rows;
pub(in crate::query) use cycle::accumulate;
pub(crate) use cycle::Step;
use cycle::{Cycle, NodeMetrics};
pub(crate) use receivers::MaterializedObservation;

pub(super) struct Executions {
    timing: bool,
    nodes: BudgetedMap<u64, Record>,
}

/// A projected source needs its own counters as soon as it is registered,
/// including when an empty lookup never requests a document.
#[derive(Clone, Copy)]
pub(super) enum ExecutionKind {
    Operator(&'static str),
    Input(&'static str, uqa_sql::result::explain::MeasuredInput),
    IndexProjection(
        &'static str,
        Option<uqa_sql::result::explain::MeasuredInput>,
    ),
}

impl From<&'static str> for ExecutionKind {
    fn from(name: &'static str) -> Self {
        Self::Operator(name)
    }
}

pub(crate) const RELATION_SCAN: &str = "Relation Scan";

struct Record {
    plan_input: Option<uqa_sql::result::explain::MeasuredInput>,
    kind: &'static str,
    io: IOUsage,
    projection: Option<IndexProjectionMetrics>,
    completed: NodeMetrics,
    running: Cycle,
}

/// The source counts rows only after the storage reader has selected a path.
pub(crate) struct IndexProjection {
    owner: super::scope::InvocationSource,
    id: u64,
}

impl IndexProjection {
    pub(crate) fn record(&self, indexed: bool, rows: usize) -> ExecResult<()> {
        let Some(collector) = self.owner.capture() else {
            return Ok(());
        };
        collector.visit_executions(|nodes| {
            let record = nodes
                .nodes
                .get_mut(&self.id)
                .ok_or_else(|| SQLError::Internal("index projection has no active scan".into()))?;
            let projection = record.projection.as_mut().ok_or_else(|| {
                SQLError::Internal("index read attributed to a non-projecting operator".into())
            })?;
            let count = if indexed {
                &mut projection.index_rows
            } else {
                &mut projection.heap_fetches
            };
            *count = u64::try_from(rows)
                .ok()
                .and_then(|rows| count.checked_add(rows))
                .ok_or_else(|| {
                    SQLError::Internal("EXPLAIN index projection count overflowed".into())
                })?;
            Ok(())
        })?;
        Ok(())
    }
}

#[derive(Clone)]
pub(super) enum Event {
    Initialize(Step),
    Consume(Step),
    Rewind(Step),
    Close(Step),
}

impl Executions {
    pub(super) fn new(control: &StorageReadControl, timing: bool) -> Self {
        Self {
            timing,
            nodes: BudgetedMap::new(control.memory()),
        }
    }

    fn register(&mut self, id: u64, kind: ExecutionKind) -> Result<(), SQLError> {
        if !self.nodes.contains_key(&id) {
            let (kind, projection, plan_input) = match kind {
                ExecutionKind::Operator(label) => (label, None, None),
                ExecutionKind::Input(label, slot) => (label, None, Some(slot)),
                ExecutionKind::IndexProjection(label, slot) => {
                    (label, Some(IndexProjectionMetrics::default()), slot)
                }
            };
            self.nodes.insert(
                id,
                Record {
                    plan_input,
                    kind,
                    io: IOUsage::default(),
                    projection,
                    completed: NodeMetrics::default(),
                    running: Cycle::default(),
                },
            )?;
        }
        Ok(())
    }

    fn record(&mut self, id: u64, event: &Event, io: IOUsage) -> ExecResult<()> {
        let record = self
            .nodes
            .get_mut(&id)
            .expect("operator was admitted before execution");
        let io = record.io.checked_add(io).ok_or_else(|| {
            crate::ExecError::Other("EXPLAIN operator I/O measurements overflowed".into())
        })?;
        let elapsed = |step: &Step| {
            if self.timing {
                step.elapsed()
            } else {
                std::time::Duration::ZERO
            }
        };
        let measured = match event {
            Event::Initialize(step) => record.running.initialize(elapsed(step)),
            Event::Consume(step) => record.running.consume(if self.timing {
                step.clone()
            } else {
                step.clone().untimed()
            }),
            Event::Close(step) => {
                record.running.initialize(elapsed(step))?;
                accumulate(&mut record.completed, record.running.finish())
            }
            Event::Rewind(step) => {
                accumulate(&mut record.completed, record.running.finish())?;
                record.running.initialize(elapsed(step))
            }
        };
        measured?;
        record.io = io;
        Ok(())
    }

    pub(super) fn snapshot(
        &self,
        control: &StorageReadControl,
    ) -> Result<BudgetedVec<ExplainNodeExecution>, SQLError> {
        let mut nodes = BudgetedVec::new(control.memory());
        for (_, record) in self.nodes.iter() {
            control.cancellation().check()?;
            let mut metrics = record.completed;
            accumulate(&mut metrics, record.running.snapshot()).map_err(physical_exec_error)?;
            nodes.push(ExplainNodeExecution {
                plan_input: record.plan_input,
                kind: record.kind,
                projection: record.projection,
                io: record.io,
                metrics,
            })?;
        }
        Ok(nodes)
    }
}

impl InvocationDiagnostics {
    pub(super) fn has_execution_scope(&self) -> bool {
        let mut current = Some(self);
        while let Some(collector) = current {
            let records = collector.records.lock();
            if records.closed {
                return false;
            }
            if records.executions.is_some() {
                return true;
            }
            current = collector.parent.as_ref().map(|parent| &***parent);
        }
        false
    }

    pub(super) fn register_execution(
        &self,
        id: u64,
        kind: impl Into<ExecutionKind>,
    ) -> Result<bool, SQLError> {
        let mut timing = false;
        let kind = kind.into();
        self.visit_executions(|nodes| {
            nodes.register(id, kind)?;
            timing |= nodes.timing;
            Ok(())
        })?;
        Ok(timing)
    }

    pub(super) fn record_execution(&self, id: u64, event: Event, io: IOUsage) -> ExecResult<()> {
        self.visit_executions(|nodes| nodes.record(id, &event, io).map_err(physical_exec_error))?;
        Ok(())
    }

    fn visit_executions(
        &self,
        mut apply: impl FnMut(&mut Executions) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let result: Result<(), SQLError> = (|| {
            let mut current = Some(self);
            while let Some(collector) = current {
                let mut records = collector.records.lock();
                if records.closed {
                    break;
                }
                if let Some(nodes) = &mut records.executions {
                    collector.control.cancellation().check()?;
                    apply(nodes)?;
                }
                current = collector.parent.as_ref().map(|parent| &***parent);
            }
            Ok(())
        })();
        if let Err(error) = &result {
            let failure = match error.sqlstate() {
                Some("57014") => Failure::Cancelled,
                Some("53200") => Failure::ExecutionMemory,
                _ => Failure::Measurement,
            };
            self.fail_execution(failure);
        }
        result
    }

    pub(super) fn fail_execution(&self, failure: Failure) {
        let mut current = Some(self);
        while let Some(collector) = current {
            let mut records = collector.records.lock();
            if records.closed {
                break;
            }
            records.failed.get_or_insert(failure);
            current = collector.parent.as_ref().map(|parent| &***parent);
        }
    }
}

fn account(
    collector: &CapturedDiagnostics,
    id: u64,
    event: Event,
    io: Option<&io::Operation>,
) -> ExecResult<()> {
    let usage = io
        .map_or(Ok(IOUsage::default()), io::Operation::finish)
        .inspect_err(|_| collector.fail_execution(Failure::Measurement))?;
    collector.record_execution(id, event, usage)
}
