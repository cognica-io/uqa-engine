//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Physical sources begin execution only when their consumer first pulls.

use crate::{Batch, ExecResult, PhysicalOperator, RowSchema, RowSource, TableScan};
use uqa_core::memory::{MemoryReservation, Produced, ProductionControl};
use uqa_sql::SQLError;

#[cfg(test)]
mod tests;

type Start<'a, T> = Box<dyn FnOnce() -> Result<T, SQLError> + Send + 'a>;
type OperatorProducer<'a> = Start<'a, Box<dyn PhysicalOperator + 'a>>;

pub(in crate::query) struct DeferredCall<'a, T>(Produced<Start<'a, T>>);

impl<'a, T> DeferredCall<'a, T> {
    pub(in crate::query) fn from_boxed(start: Start<'a, T>) -> Self {
        Self(
            ProductionControl::uncontrolled()
                .finish(start, None)
                .expect("ordinary deferred callback"),
        )
    }

    /// Reserve both boxes before erasing the callback's size. The source keeps its own reservation after the first pull.
    pub(in crate::query) fn for_source<S>(
        start: impl FnOnce() -> Result<T, SQLError> + Send + 'a,
        control: &ProductionControl<'_>,
    ) -> Result<(Self, Option<MemoryReservation>), SQLError> {
        let callback = control.reserve(size_of_val(&start))?;
        let source = control.reserve(size_of::<S>())?;
        let start: Start<'a, T> = Box::new(start);
        Ok((Self(control.finish(start, callback)?), source))
    }

    pub(in crate::query) fn invoke(self) -> Result<T, SQLError> {
        let (start, memory) = self.0.into_parts();
        let result = start();
        drop(memory);
        result
    }
}

pub(in crate::query) struct DeferredOperator<'a> {
    schema: RowSchema,
    pending: Option<DeferredCall<'a, Box<dyn PhysicalOperator + 'a>>>,
    inner: Option<Box<dyn PhysicalOperator + 'a>>,
    failed: bool,
    _memory: Option<MemoryReservation>,
}

impl<'a> DeferredOperator<'a> {
    /// A complete physical descriptor can defer production until the first pull. Open public columns or execution-owned metadata need the producer's descriptor before consumers bind names, wildcards and score sources.
    #[cfg(test)]
    pub(in crate::query) fn from_bound_schema(
        schema: Option<RowSchema>,
        pending: OperatorProducer<'a>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> {
        match schema {
            Some(schema) if !schema.columns_are_open(None) => {
                Ok(Box::new(Self::new(schema, pending)))
            }
            _ => pending(),
        }
    }

    /// Admit the concrete deferred callback before erasing its type, and retain its lease only until invocation or cancellation drops that callback. Open descriptors execute directly without allocating a deferred wrapper.
    pub(in crate::query) fn from_bound_schema_with_control<F>(
        schema: Option<RowSchema>,
        pending: F,
        control: &ProductionControl<'_>,
    ) -> Result<Box<dyn PhysicalOperator + 'a>, SQLError>
    where
        F: FnOnce() -> Result<Box<dyn PhysicalOperator + 'a>, SQLError> + Send + 'a,
    {
        control.check()?;
        let Some(schema) = schema.filter(|schema| !schema.columns_are_open(None)) else {
            return pending();
        };
        let (pending, memory) = DeferredCall::for_source::<Self>(pending, control)?;
        Ok(Box::new(Self {
            schema,
            pending: Some(pending),
            inner: None,
            failed: false,
            _memory: memory,
        }))
    }

    pub(in crate::query) fn new(schema: RowSchema, pending: OperatorProducer<'a>) -> Self {
        Self {
            schema,
            pending: Some(DeferredCall::from_boxed(pending)),
            inner: None,
            failed: false,
            _memory: None,
        }
    }

    pub(in crate::query) fn from_rows(
        schema: RowSchema,
        pending: Box<dyn FnOnce() -> Result<Box<dyn RowSource>, SQLError> + Send + 'a>,
    ) -> Self {
        Self::new(
            schema,
            Box::new(move || Ok(Box::new(TableScan::new(pending()?)))),
        )
    }

    fn input(&mut self) -> ExecResult<&mut Box<dyn PhysicalOperator + 'a>> {
        if self.failed {
            return Err(
                SQLError::Internal("deferred source initialization already failed".into()).into(),
            );
        }
        if self.inner.is_none() {
            self.failed = true;
            let pending = self.pending.take().ok_or_else(|| {
                SQLError::Internal("deferred source was already closed or failed".into())
            })?;
            let source = pending.invoke()?;
            let (source, ()) =
                crate::physical::construction::OperatorBuild::run(source, |source| {
                    if source.row_schema() != &self.schema {
                        return Err(SQLError::Internal(
                            "deferred source changed its bound row schema".into(),
                        ));
                    }
                    Ok(())
                })?;
            self.inner = Some(source);
            self.inner.as_mut().expect("initialized source").open()?;
            self.failed = false;
        }
        Ok(self.inner.as_mut().expect("initialized source"))
    }
}

impl PhysicalOperator for DeferredOperator<'_> {
    fn row_schema(&self) -> &RowSchema {
        &self.schema
    }
    fn backward_scan_support(&self) -> crate::BackwardScanSupport {
        crate::BackwardScanSupport::Materialize
    }
    fn estimated_cardinality(&self) -> Option<u64> {
        self.inner
            .as_ref()
            .and_then(|inner| inner.estimated_cardinality())
    }
    fn open(&mut self) -> ExecResult<()> {
        if let Some(inner) = &mut self.inner {
            self.failed = true;
            inner.open()?;
            self.failed = false;
        }
        Ok(())
    }
    fn next(&mut self) -> ExecResult<Option<Batch>> {
        self.input()?.next()
    }
    fn next_with_demand(&mut self, rows: std::num::NonZeroUsize) -> ExecResult<Option<Batch>> {
        self.input()?.next_with_demand(rows)
    }
    fn consume_into_aggregate(
        &mut self,
        executor: &mut dyn crate::AggregateExecutor,
    ) -> ExecResult<bool> {
        self.input()?.consume_into_aggregate(executor)
    }
    fn close(&mut self) -> ExecResult<()> {
        self.pending = None;
        if let Some(mut inner) = self.inner.take() {
            inner.close()?;
        }
        Ok(())
    }
}
