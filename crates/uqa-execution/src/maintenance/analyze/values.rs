//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Capture statistics observations and sort their exact Core identities within the caller's allowance.

use std::sync::Arc;
use uqa_core::{CancellationToken, Value};
use uqa_sql::SQLError;
use uqa_storage::{DocumentStore, StorageBackendResult};

use crate::{
    physical::physical_exec_error,
    spill::{SharedSpill, SharedSpillReader, SpillBatchWriter, SpillRows},
    ExternalSort, PhysicalRow, RowSchema, SpillBuffer, SpillScan,
};

#[cfg(test)]
mod tests;

#[derive(Default)]
pub struct ColumnObservationCounts {
    pub nulls: u64,
    pub omitted: u64,
    pub comparable: u64,
    pub total_width: u64,
}

pub struct AnalyzeObservations {
    pub row_count: u64,
    pub counts: Vec<ColumnObservationCounts>,
    pub values: SortedColumnValues,
}

impl AnalyzeObservations {
    /// Open a fresh replay iterator over the already-sorted column observations.
    pub fn replay(&self) -> Result<SortedColumnValues, SQLError> {
        self.values.replay()
    }
}

/// The caller supplies retained snapshots in hierarchy order and the existing value-eligibility policy. Collection finishes before the distribution reader can publish any statistics.
pub fn collect_values(
    snapshots: impl IntoIterator<Item = StorageBackendResult<Arc<dyn DocumentStore>>>,
    columns: &[String],
    bytes: usize,
    cancellation: &CancellationToken,
    accepts: impl Fn(&Value) -> bool,
) -> Result<AnalyzeObservations, SQLError> {
    collect_values_with_types(
        snapshots,
        columns,
        &[],
        bytes,
        cancellation,
        uqa_core::memory::ProductionControl::uncontrolled(),
        accepts,
    )
}

struct ValueCollector<'a, F> {
    column_types: &'a [Option<uqa_sql::ast::ColumnType>],
    counts: Vec<ColumnObservationCounts>,
    rows: SpillBuffer,
    writer: SpillBatchWriter,
    control: uqa_core::memory::ProductionControl<'a>,
    accepts: F,
}

impl<F: Fn(&Value) -> bool> ValueCollector<'_, F> {
    fn record(&mut self, column: usize, value: Value) -> Result<(), SQLError> {
        let count = &mut self.counts[column];
        if matches!(value, Value::Null) {
            return add(&mut count.nulls, 1);
        }
        let ty = self.column_types.get(column).and_then(Option::as_ref);
        let width = match ty {
            Some(ty) => uqa_sql::catalog::pg_typed_value_storage_width_with_control(
                &value,
                ty,
                &self.control,
            )?,
            None => uqa_sql::catalog::pg_value_storage_width_with_control(&value, &self.control)?,
        };
        add(&mut count.total_width, width)?;
        if !(self.accepts)(&value) {
            return add(&mut count.omitted, 1);
        }
        let ordered = ty.is_none_or(uqa_sql::catalog::pg_type_supports_scalar_histogram);
        if uqa_sql::catalog::is_histogram_comparable_value(&value, ordered) {
            add(&mut count.comparable, 1)?;
        }
        self.writer
            .push(
                &mut self.rows,
                PhysicalRow::from_values(vec![
                    Value::Int(i64::try_from(column).map_err(|_| overflow())?),
                    value,
                ]),
            )
            .map_err(physical_exec_error)
    }
}

/// Typed variant of [`collect_values`] using declared column types and active resource controls to compute exact `PostgreSQL` 18 datum widths and comparable counts.
pub fn collect_values_with_types(
    snapshots: impl IntoIterator<Item = StorageBackendResult<Arc<dyn DocumentStore>>>,
    columns: &[String],
    column_types: &[Option<uqa_sql::ast::ColumnType>],
    bytes: usize,
    cancellation: &CancellationToken,
    control: uqa_core::memory::ProductionControl<'_>,
    accepts: impl Fn(&Value) -> bool,
) -> Result<AnalyzeObservations, SQLError> {
    cancellation.check()?;
    control.check()?;
    let schema = RowSchema::with_internal_relation_types(
        uqa_sql::ast::InternalRelationId::allocate(),
        vec![None; 2],
    );
    let fields = columns.iter().map(String::as_str).collect::<Vec<_>>();
    let mut collector = ValueCollector {
        column_types,
        counts: (0..columns.len())
            .map(|_| ColumnObservationCounts::default())
            .collect(),
        rows: SpillBuffer::new(bytes / 8),
        writer: SpillBatchWriter::new(schema.clone()).map_err(physical_exec_error)?,
        control,
        accepts,
    };
    let mut row_count = 0;
    for snapshot in snapshots {
        let snapshot = snapshot.map_err(storage)?;
        let mut after = None;
        loop {
            cancellation.check()?;
            control.check()?;
            let ids = snapshot.next_doc_ids(after, 128).map_err(storage)?;
            if ids.is_empty() {
                break;
            }
            after = ids.last().copied();
            add(
                &mut row_count,
                u64::try_from(ids.len()).map_err(|_| overflow())?,
            )?;
            let mut failure = None;
            let result = snapshot.for_each_fields_multi(&ids, &fields, &mut |_, values| {
                let result = (|| {
                    cancellation.check()?;
                    if values.len() != columns.len() {
                        return Err(SQLError::Internal(
                            "ANALYZE projection changed its column count".into(),
                        ));
                    }
                    for (column, value) in values.into_iter().enumerate() {
                        collector.record(column, value)?;
                    }
                    Ok::<_, SQLError>(())
                })();
                if let Err(error) = result {
                    failure = Some(error);
                    return false;
                }
                true
            });
            if let Some(error) = failure {
                return Err(error);
            }
            result.map_err(storage)?;
        }
    }
    collector
        .writer
        .finish(&mut collector.rows)
        .map_err(physical_exec_error)?;
    let values = materialize_sorted_values(schema, collector.rows, bytes, cancellation)?;
    Ok(AnalyzeObservations {
        row_count,
        counts: collector.counts,
        values,
    })
}

fn materialize_sorted_values(
    schema: RowSchema,
    rows: SpillBuffer,
    bytes: usize,
    cancellation: &CancellationToken,
) -> Result<SortedColumnValues, SQLError> {
    // Each merge input owns a decoded batch. Share the sort allowance across all input readers and its output instead of granting the entire allowance to every run.
    let run_bytes = bytes / (crate::external_sort::EXTERNAL_SORT_MERGE_FAN_IN + 2);
    let sorted = ExternalSort::physical_columns(
        Box::new(SpillScan::new(schema, rows)),
        vec![0, 1],
        run_bytes,
        cancellation,
    )
    .map_err(physical_exec_error)?;
    let shared = sorted
        .into_sorted_shared_spill()
        .map_err(physical_exec_error)?;
    SortedColumnValues::new(shared, cancellation.clone())
}

pub struct SortedColumnValues {
    shared: Option<SharedSpill>,
    rows: Option<SpillRows<SharedSpillReader>>,
    exhausted: bool,
    cancellation: CancellationToken,
}

impl SortedColumnValues {
    fn new(shared: Option<SharedSpill>, cancellation: CancellationToken) -> Result<Self, SQLError> {
        let rows = shared
            .as_ref()
            .map(|shared| shared.read_rows().map_err(physical_exec_error))
            .transpose()?;
        Ok(Self {
            shared,
            rows,
            exhausted: false,
            cancellation,
        })
    }

    pub fn replay(&self) -> Result<Self, SQLError> {
        Self::new(self.shared.clone(), self.cancellation.clone())
    }
}

impl Iterator for SortedColumnValues {
    type Item = Result<(usize, Value), SQLError>;

    fn next(&mut self) -> Option<Self::Item> {
        if self.exhausted {
            return None;
        }
        if let Err(error) = self.cancellation.check() {
            self.exhausted = true;
            return Some(Err(error.into()));
        }
        match self.rows.as_mut()?.next()? {
            Ok(row) => Some((|| {
                let values: [Value; 2] =
                    row.row
                        .into_prefix(2)
                        .into_physical_values()
                        .try_into()
                        .map_err(|_| SQLError::Internal("invalid ANALYZE value width".into()))?;
                let [Value::Int(column), value] = values else {
                    return Err(SQLError::Internal("invalid ANALYZE column identity".into()));
                };
                Ok((usize::try_from(column).map_err(|_| overflow())?, value))
            })()),
            Err(error) => {
                self.exhausted = true;
                Some(Err(physical_exec_error(error)))
            }
        }
    }
}

fn storage(error: uqa_storage::StorageBackendError) -> SQLError {
    crate::storage_errors::storage_error("collect ANALYZE values", &error)
}

fn overflow() -> SQLError {
    SQLError::Internal("ANALYZE observation count overflow".into())
}

fn add(target: &mut u64, count: u64) -> Result<(), SQLError> {
    *target = target.checked_add(count).ok_or_else(overflow)?;
    Ok(())
}
