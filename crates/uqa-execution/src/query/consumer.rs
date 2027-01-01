//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Row-delivery and directional-control protocol for physical query execution.

use crate::{Batch, OwnedPhysicalRow, RowSchema};
use uqa_sql::SQLError;

pub trait QueryRowConsumer {
    /// Source slots belong to this block only. Parameterized scans may create
    /// multiple physical instances for a single input.
    fn join_children(&self) -> &[crate::query::measurement::JoinSlot] {
        &[]
    }

    /// The physical table reader for the query whose output is being explained.
    fn measured_input(&self) -> Option<uqa_sql::result::explain::MeasuredInput> {
        None
    }

    fn scan_observation(&self) -> Option<crate::query::measurement::ScanObservation> {
        None
    }

    /// Collect the independently executed inputs of the query producing these rows.
    fn scalar_measurements(&self) -> Option<super::measurement::ScalarMeasurements> {
        None
    }

    fn begin(&self, columns: &[String], schema: &RowSchema) -> Result<(), SQLError>;

    /// Physical consumers may forward a retrieval score to a later projection.
    /// Consumers that publish only the selected columns can discard it.
    fn retains_unprojected_scores(&self) -> bool {
        true
    }

    /// Let a complete native result consumer collect borrowed values after `begin` and input `open`. The default declines without consuming input; arbitrary callbacks retain their ordinary row-delivery boundary.
    fn collect_native_materialized(
        &self,
        _operator: &mut dyn crate::PhysicalOperator,
        _cancellation: &uqa_core::CancellationToken,
    ) -> crate::ExecResult<bool> {
        Ok(false)
    }

    fn consume(&self, row: OwnedPhysicalRow) -> Result<QueryConsumerControl, SQLError>;

    fn consume_batch(&self, batch: Batch) -> Result<QueryConsumerControl, SQLError> {
        for row in batch.rows {
            let control = self.consume(OwnedPhysicalRow::new(batch.schema.clone(), row))?;
            if control != QueryConsumerControl::Continue {
                return Ok(control);
            }
        }
        Ok(QueryConsumerControl::Continue)
    }

    /// Requested output rows before this consumer receives control. The default retains row-level demand for stop and error boundaries. A consumer that accepts all input without per-row observable effects or failures may return `None`; native batches additionally require the producer's ordering guarantee.
    fn input_demand(&self) -> Option<std::num::NonZeroUsize> {
        Some(crate::physical::demand::ONE)
    }

    /// Whether UNION ALL may deliver directly from each child instead of its ordinary set operator.
    fn streams_set_inputs(&self) -> bool {
        true
    }

    fn uses_directional_scan(&self) -> bool {
        false
    }

    fn directional_scan_prepared(
        &self,
        _support: crate::BackwardScanSupport,
    ) -> Result<(), SQLError> {
        Ok(())
    }

    fn scan_direction(&self) -> crate::PhysicalScanDirection {
        crate::PhysicalScanDirection::default()
    }

    fn direction_exhausted(&self) -> Result<QueryConsumerControl, SQLError> {
        Ok(QueryConsumerControl::Stop)
    }

    fn rewound(&self) -> Result<QueryConsumerControl, SQLError> {
        Ok(QueryConsumerControl::Continue)
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum QueryConsumerControl {
    Continue,
    Stop,
    Rewind,
}

#[derive(Clone)]
pub enum QueryOutputMode<'a> {
    Rows,
    SharedSpill,
    ExistsKeySet(Option<&'a dyn uqa_sql::expr::SQLValueCatalog>),
    RowConsumer(std::rc::Rc<dyn QueryRowConsumer + 'a>),
}

impl QueryOutputMode<'_> {
    pub(crate) fn retains_unprojected_scores(&self) -> bool {
        match self {
            Self::Rows | Self::SharedSpill => true,
            Self::ExistsKeySet(_) => false,
            Self::RowConsumer(consumer) => consumer.retains_unprojected_scores(),
        }
    }
}
