//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Table-function rows whose call starts at the first row request, as `PostgreSQL`'s function scan evaluates its call only when it is first asked for a row.

use crate::query::deferred::DeferredCall;
use crate::{PhysicalProjectRows, PhysicalRow};
use uqa_core::memory::{MemoryReservation, ProductionControl};
use uqa_sql::SQLError;

/// The rows of a table-function call that has not started yet. The first row request evaluates the call's arguments and starts its stream; a consumer that requests no row never evaluates the call.
pub struct DeferredTableFunctionRows<'a> {
    start: Option<DeferredCall<'a, PhysicalProjectRows>>,
    rows: Option<PhysicalProjectRows>,
    _memory: Option<MemoryReservation>,
}

impl<'a> DeferredTableFunctionRows<'a> {
    pub fn new(start: impl FnOnce() -> Result<PhysicalProjectRows, SQLError> + Send + 'a) -> Self {
        Self {
            start: Some(DeferredCall::from_boxed(Box::new(start))),
            rows: None,
            _memory: None,
        }
    }

    pub(in crate::query) fn stream_with_control(
        start: impl FnOnce() -> Result<PhysicalProjectRows, SQLError> + Send + 'a,
        control: &ProductionControl<'_>,
    ) -> Result<crate::SQLRowStream<'a, PhysicalRow>, SQLError> {
        let (start, memory) = DeferredCall::for_source::<Self>(start, control)?;
        Ok(crate::SQLRowStream::from_source(Self {
            start: Some(start),
            rows: None,
            _memory: memory,
        }))
    }
}

impl crate::SQLRowSource<PhysicalRow> for DeferredTableFunctionRows<'_> {
    fn next_row(&mut self) -> Result<Option<PhysicalRow>, SQLError> {
        if let Some(start) = self.start.take() {
            self.rows = Some(start.invoke()?);
        }
        self.rows
            .as_mut()
            .map_or(Ok(None), |rows| rows.next().transpose())
    }

    fn close(&mut self) -> Result<(), SQLError> {
        self.start = None;
        self.rows.take().map_or(Ok(()), |mut rows| rows.close())
    }
}

#[cfg(test)]
mod tests;
