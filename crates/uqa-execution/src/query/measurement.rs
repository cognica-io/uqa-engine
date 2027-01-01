//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Measure actual output production without including the receiving sink's work.

use super::diagnostics::io::Operation;
use std::{
    cell::Cell,
    time::{Duration, Instant},
};
use uqa_core::{
    io_usage::{IOContext, IOUsage},
    memory::MemoryBudget,
};
use uqa_sql::{result::explain::ExplainNodeMetrics, SQLError};

mod sources;
pub use sources::{JoinSlot, ScanObservation};

#[cfg(test)]
mod io_tests;
#[cfg(test)]
mod tests;

/// Measurements are attached only to the scalar arena owned by EXPLAIN's direct row consumer. A nested query may reuse the same slot numbers.
#[derive(Clone)]
pub struct ScalarMeasurements {
    pub(crate) slots: uqa_sql::result::explain::InitPlanMetrics,
    pub(crate) filters: std::sync::Arc<uqa_core::memory::Produced<Vec<Option<ScanObservation>>>>,
    pub(crate) timing: bool,
    pub(crate) memory: MemoryBudget,
}

pub struct QueryMeasurement {
    clock: Option<fn() -> Instant>,
    running: Cell<Option<Running>>,
    completed: Cell<ExplainNodeMetrics>,
    io: Cell<IOUsage>,
    parent: IOContext,
    pub(crate) initializers: Option<ScalarMeasurements>,
    pub(crate) join_children: Option<uqa_core::memory::Produced<Vec<JoinSlot>>>,
    pub(crate) input: Option<uqa_sql::result::explain::MeasuredInput>,
    pub(crate) filter: Option<ScanObservation>,
    memory: MemoryBudget,
}

/// A relation destination executes EXPLAIN's selected query with its original measurement owner, while retaining its separate declared definition.
#[derive(Clone, Copy)]
pub struct ExplainedQuery<'a> {
    pub plan: &'a uqa_sql::plan::QueryPlan,
    pub measurement: &'a QueryMeasurement,
}

#[derive(Clone, Copy)]
struct Running {
    started: Option<Instant>,
    downstream: Duration,
    first_output: Option<Duration>,
    rows: u64,
}

impl QueryMeasurement {
    pub(crate) fn new(timing: bool, memory: &MemoryBudget) -> Self {
        Self {
            clock: timing.then_some(Instant::now),
            running: Cell::new(None),
            completed: Cell::new(ExplainNodeMetrics::default()),
            io: Cell::new(IOUsage::default()),
            parent: IOContext::current(),
            initializers: None,
            join_children: None,
            input: None,
            filter: None,
            memory: memory.clone(),
        }
    }

    pub(crate) fn track_join_inputs(
        &mut self,
        inputs: &[uqa_sql::result::explain::JoinInput],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        use uqa_sql::result::explain::JoinAccess;
        let mut slots = uqa_core::memory::ProductionVec::new(*control);
        slots.reserve(inputs.len())?;
        for input in inputs {
            let children = match &input.access {
                JoinAccess::Relation(_) => [0; 2],
                JoinAccess::Join {
                    strategy,
                    outer,
                    inner,
                    ..
                } => {
                    if strategy.inner_is_left() {
                        [*inner, *outer]
                    } else {
                        [*outer, *inner]
                    }
                }
            };
            let observation = match &input.access {
                JoinAccess::Relation(scan) => ScanObservation::for_scan(scan, control)?,
                JoinAccess::Join {
                    sort_key: Some(_), ..
                } => Some(ScanObservation::new(control)?),
                JoinAccess::Join { .. } => None,
            };
            slots.push_produced(control.finish(
                JoinSlot {
                    children,
                    observation,
                },
                control.empty_reservation(),
            )?)?;
        }
        self.join_children = Some(slots.finish()?);
        Ok(())
    }

    pub(crate) fn join_metrics(
        &self,
        nodes: &[uqa_sql::result::explain::ExplainNodeExecution],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<
        Option<uqa_core::memory::Produced<Vec<uqa_sql::result::explain::JoinMetrics>>>,
        SQLError,
    > {
        let Some(slots) = &self.join_children else {
            return Ok(None);
        };
        let mut totals = uqa_core::memory::ProductionVec::new(*control);
        totals.reserve(slots.len())?;
        for _ in slots.iter() {
            totals.push_copy(uqa_sql::result::explain::JoinMetrics::default())?;
        }
        for node in nodes {
            control.check()?;
            if let Some(input) = node.plan_input {
                use uqa_sql::result::explain::MeasuredInput;
                let missing = || SQLError::Internal("unexpected join input slot".into());
                let total = match input {
                    MeasuredInput::Direct => continue,
                    MeasuredInput::Source(slot) => {
                        &mut totals
                            .as_mut_slice()
                            .get_mut(slot)
                            .ok_or_else(missing)?
                            .source
                    }
                    MeasuredInput::Preparation(slot) => {
                        &mut totals
                            .as_mut_slice()
                            .get_mut(slot)
                            .ok_or_else(missing)?
                            .preparation
                    }
                };
                super::diagnostics::executions::accumulate(total, node.metrics)
                    .map_err(crate::physical::physical_exec_error)?;
            }
        }
        for (slot, total) in slots.iter().zip(totals.as_mut_slice()) {
            if let Some(observation) = &slot.observation {
                total.source.rows_removed_by_filter = observation.rejected();
                total.sort_method = observation.method();
            }
        }
        Ok(Some(totals.finish()?))
    }

    pub(crate) fn metrics(&self) -> ExplainNodeMetrics {
        let mut metrics = self.completed.get();
        metrics.rows_removed_by_filter = self.filter.as_ref().and_then(ScanObservation::rejected);
        metrics
    }

    pub(crate) fn io(&self) -> IOUsage {
        self.io.get()
    }

    /// The execution owner starts and finishes one invocation; constructing or describing a destination does not count as execution.
    pub(crate) fn run<T>(
        &self,
        execute: impl FnOnce() -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        if self.running.get().is_some() {
            return Err(SQLError::Internal(
                "query measurement already executing".into(),
            ));
        }
        let io = Operation::enter(&self.parent, &self.memory)?;
        self.running.set(Some(Running {
            started: self.now(),
            downstream: Duration::ZERO,
            first_output: None,
            rows: 0,
        }));
        let guard = Invocation(self);
        let result = execute();
        let completed = self.finish(io.as_ref());
        drop(guard);
        combine(result, completed)
    }

    /// Count rows before handing them to the destination, then exclude only that handoff. Empty batches do not establish startup time.
    pub(crate) fn output<T>(
        &self,
        rows: usize,
        consume: impl FnOnce() -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let mut running = self.running.get().ok_or_else(inactive)?;
        running.rows = running
            .rows
            .checked_add(u64::try_from(rows).map_err(|_| overflow())?)
            .ok_or_else(overflow)?;
        if rows != 0 && running.first_output.is_none() {
            running.first_output = Some(self.elapsed(running)?);
        }
        self.running.set(Some(running));
        let started = self.now();
        let _parent = self.parent.enter();
        let result = consume();
        let paused = self.pause(started);
        combine(result, paused)
    }

    fn now(&self) -> Option<Instant> {
        self.clock.map(|now| now())
    }

    fn elapsed(&self, running: Running) -> Result<Duration, SQLError> {
        match running.started {
            Some(started) => self
                .now()
                .expect("timed invocation")
                .checked_duration_since(started)
                .and_then(|elapsed| elapsed.checked_sub(running.downstream))
                .ok_or_else(overflow),
            None => Ok(Duration::ZERO),
        }
    }

    fn pause(&self, started: Option<Instant>) -> Result<(), SQLError> {
        if let Some(started) = started {
            let mut running = self.running.get().ok_or_else(inactive)?;
            running.downstream = running
                .downstream
                .checked_add(
                    self.now()
                        .expect("timed destination")
                        .checked_duration_since(started)
                        .ok_or_else(overflow)?,
                )
                .ok_or_else(overflow)?;
            self.running.set(Some(running));
        }
        Ok(())
    }

    fn finish(&self, operation: Option<&Operation>) -> Result<(), SQLError> {
        let running = self.running.get().ok_or_else(inactive)?;
        let elapsed = self.elapsed(running)?;
        let completed = self.completed.get();
        let io = self
            .io
            .get()
            .checked_add(operation.map_or(Ok(IOUsage::default()), Operation::finish)?)
            .ok_or_else(overflow)?;
        let completed = ExplainNodeMetrics {
            rows: completed
                .rows
                .checked_add(running.rows)
                .ok_or_else(overflow)?,
            loops: completed.loops.checked_add(1).ok_or_else(overflow)?,
            rows_removed_by_filter: None,
            startup: completed
                .startup
                .checked_add(running.first_output.unwrap_or(elapsed))
                .ok_or_else(overflow)?,
            total: completed.total.checked_add(elapsed).ok_or_else(overflow)?,
        };
        self.completed.set(completed);
        self.io.set(io);
        Ok(())
    }
}

struct Invocation<'a>(&'a QueryMeasurement);

impl Drop for Invocation<'_> {
    fn drop(&mut self) {
        self.0.running.set(None);
    }
}

fn inactive() -> SQLError {
    SQLError::Internal("query output measurement has no executing invocation".into())
}

fn overflow() -> SQLError {
    SQLError::Internal("EXPLAIN execution measurements overflowed".into())
}

fn combine<T>(
    result: Result<T, SQLError>,
    accounting: Result<(), SQLError>,
) -> Result<T, SQLError> {
    match (result, accounting) {
        (Ok(value), Ok(())) => Ok(value),
        (Err(error), Ok(())) | (Ok(_), Err(error)) => Err(error),
        (Err(error), Err(accounting)) => {
            Err(error.with_cleanup(accounting, "record EXPLAIN execution measurements"))
        }
    }
}
