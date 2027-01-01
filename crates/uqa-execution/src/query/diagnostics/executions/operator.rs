//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Forward every physical capability while measuring the request that actually invokes it.

use super::{instance::Instance, receivers::AggregateReceiver, Event, Step};
use crate::{
    physical::construction::OperatorBuild, query::diagnostics::QueryDiagnostics,
    BackwardScanSupport, Batch, ExecResult, PhysicalOperator, PhysicalOrder, PhysicalScanDirection,
    RowSchema,
};
use std::{cell::RefCell, num::NonZeroUsize};
use uqa_sql::SQLError;

struct ObservedOperator<'a> {
    input: Box<dyn PhysicalOperator + 'a>,
    instance: Instance<'a>,
}

impl QueryDiagnostics {
    pub(crate) fn observe<'a>(
        &'a self,
        input: Box<dyn PhysicalOperator + 'a>,
        kind: &'static str,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        self.observe_source(input, kind, None)
    }

    pub(crate) fn observe_source<'a>(
        &'a self,
        input: Box<dyn PhysicalOperator + 'a>,
        label: &'static str,
        slot: Option<usize>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        self.observe_input(
            input,
            label,
            slot.map(uqa_sql::result::explain::MeasuredInput::Source),
        )
    }

    pub(crate) fn observe_join_sort<'a>(
        &'a self,
        input: Box<dyn PhysicalOperator + 'a>,
        slot: Option<usize>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        self.observe_input(
            input,
            "Sort",
            slot.map(uqa_sql::result::explain::MeasuredInput::Preparation),
        )
    }

    pub(crate) fn observe_input<'a>(
        &'a self,
        input: Box<dyn PhysicalOperator + 'a>,
        label: &'static str,
        slot: Option<uqa_sql::result::explain::MeasuredInput>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        let kind = slot.map_or_else(
            || super::ExecutionKind::Operator(label),
            |slot| super::ExecutionKind::Input(label, slot),
        );
        let (input, instance) = OperatorBuild::run(input, |_| {
            self.instance(kind, size_of::<ObservedOperator<'_>>())
        })?;
        Ok(observed(input, instance))
    }

    /// Hash construction consumes its entire input before the table is ready.
    /// An empty probe can skip the build, in which case no loop is recorded.
    pub(crate) fn measure_hash_build(
        &self,
        slot: usize,
        build: impl FnOnce() -> ExecResult<u64>,
    ) -> ExecResult<()> {
        let kind = super::ExecutionKind::Input(
            "Hash",
            uqa_sql::result::explain::MeasuredInput::Preparation(slot),
        );
        let Some(instance) = self.instance(kind, 0)? else {
            return build().map(|_| ());
        };
        instance.perform(
            &mut (),
            |(), step| {
                let rows = build()?;
                if let Some(step) = step {
                    step.ready(rows)?;
                }
                Ok(())
            },
            |_, step| Event::Consume(step),
            None,
        )
    }

    /// Admit the instance before constructing a deferred index reader so the
    /// reader and its operator report to the same invocation and execution ID.
    pub(crate) fn observe_index_projection<'a>(
        &'a self,
        scan: &'static str,
        slot: Option<uqa_sql::result::explain::MeasuredInput>,
        build: impl FnOnce(
            Option<super::IndexProjection>,
        ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        let instance = self.instance(
            super::ExecutionKind::IndexProjection(scan, slot),
            size_of::<ObservedOperator<'_>>(),
        )?;
        let input = build(instance.as_ref().map(Instance::index_projection))?;
        Ok(observed(input, instance))
    }
}

fn observed<'a>(
    input: Box<dyn PhysicalOperator + 'a>,
    instance: Option<Instance<'a>>,
) -> Box<dyn PhysicalOperator + 'a> {
    match instance {
        Some(instance) => Box::new(ObservedOperator { input, instance }),
        None => input,
    }
}

impl ObservedOperator<'_> {
    fn pull(
        &mut self,
        call: impl FnOnce(&mut dyn PhysicalOperator) -> ExecResult<Option<Batch>>,
    ) -> ExecResult<Option<Batch>> {
        self.instance.perform(
            self.input.as_mut(),
            |input, step| {
                let batch = call(input)?;
                if let (Some(step), Some(batch)) = (step, &batch) {
                    step.ready(batch.rows.len())?;
                }
                Ok(batch)
            },
            |_, step| Event::Consume(step),
            None,
        )
    }
}

impl PhysicalOperator for ObservedOperator<'_> {
    fn row_schema(&self) -> &RowSchema {
        self.input.row_schema()
    }
    fn schema(&self) -> &[String] {
        self.input.schema()
    }
    fn estimated_cardinality(&self) -> Option<u64> {
        self.input.estimated_cardinality()
    }
    fn output_ordering(&self) -> &[PhysicalOrder] {
        self.input.output_ordering()
    }
    fn backward_scan_support(&self) -> BackwardScanSupport {
        self.input.backward_scan_support()
    }
    fn supports_batched_consumption(&self) -> bool {
        self.input.supports_batched_consumption()
    }

    fn open(&mut self) -> ExecResult<()> {
        self.instance.perform(
            self.input.as_mut(),
            |input, _| input.open(),
            |_, step| Event::Initialize(step),
            None,
        )
    }
    fn next(&mut self) -> ExecResult<Option<Batch>> {
        self.pull(|input| input.next())
    }
    fn next_with_demand(&mut self, rows: NonZeroUsize) -> ExecResult<Option<Batch>> {
        self.pull(|input| input.next_with_demand(rows))
    }
    fn next_direction(&mut self, direction: PhysicalScanDirection) -> ExecResult<Option<Batch>> {
        self.pull(|input| input.next_direction(direction))
    }
    fn rewind(&mut self) -> ExecResult<()> {
        self.instance.perform(
            self.input.as_mut(),
            |input, _| input.rewind(),
            |result, step| {
                if result.is_ok() {
                    Event::Rewind(step)
                } else {
                    Event::Initialize(step)
                }
            },
            None,
        )
    }
    fn close(&mut self) -> ExecResult<()> {
        self.instance.perform(
            self.input.as_mut(),
            |input, _| input.close(),
            |_, step| Event::Close(step),
            Some(PhysicalOperator::close),
        )
    }
    fn consume_into_aggregate(
        &mut self,
        executor: &mut dyn crate::relational::AggregateExecutor,
    ) -> ExecResult<bool> {
        self.instance.perform(
            self.input.as_mut(),
            |input, step| match step {
                Some(step) => input.consume_into_aggregate(&mut AggregateReceiver {
                    inner: executor,
                    step,
                }),
                None => input.consume_into_aggregate(executor),
            },
            probe_event,
            None,
        )
    }
    fn collect_materialized(
        &mut self,
        sink: &mut crate::query::output::MaterializedResultSink<'_>,
    ) -> ExecResult<bool> {
        self.instance.perform(
            self.input.as_mut(),
            |input, step| {
                let Some(step) = step else {
                    return input.collect_materialized(sink);
                };
                let observed = RefCell::new(step.clone());
                let result = sink.observe(&observed, |sink| input.collect_materialized(sink));
                *step = observed.into_inner();
                result
            },
            probe_event,
            None,
        )
    }
}

fn probe_event(result: &ExecResult<bool>, step: Step) -> Event {
    if matches!(result, Ok(false)) {
        Event::Initialize(step)
    } else {
        Event::Consume(step)
    }
}

#[cfg(test)]
mod tests;
