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

pub(super) use super::super::scan::ROW_BATCH;
pub use super::super::scan::{
    RelationProgress as RelationSample, RelationScan as AnalyzeSource,
    ScanProgress as SampleProgress,
};

/// Physical datum sizes on a new heap version. Keep the catalog attribute
/// number so that renames and dropped predecessors do not move the totals.
pub type VersionWidths<'a> = uqa_core::memory::ProductionSmallVec<'a, [(i16, u64); 4]>;

pub fn version_widths<'a>(
    columns: &[uqa_sql::ast::ColumnDef],
    fields: &uqa_storage::document_store::Document,
    control: uqa_core::memory::ProductionControl<'a>,
) -> Result<VersionWidths<'a>, SQLError> {
    let mut result = VersionWidths::new(control);
    for column in columns {
        control.check()?;
        let Some(number) = column.attribute_number else {
            continue;
        };
        let ty = uqa_sql::catalog::domain::underlying_type(&column.ty);
        if !matches!(ty, uqa_sql::ColumnType::Named(_))
            && uqa_sql::catalog::type_metadata::pg_type_len(ty) > 0
        {
            continue;
        }
        if let Some(value) = fields.get(column.name.as_str()) {
            let width =
                uqa_sql::catalog::pg_typed_value_storage_width_with_control(value, ty, &control)?;
            if width != 0 {
                result.push((number, width))?;
            }
        }
    }
    Ok(result)
}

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

pub(super) struct ValueCollector<'a, F> {
    column_types: &'a [Option<uqa_sql::ast::ColumnType>],
    counts: Vec<ColumnObservationCounts>,
    row_count: u64,
    schema: RowSchema,
    rows: SpillBuffer,
    writer: SpillBatchWriter,
    control: uqa_core::memory::ProductionControl<'a>,
    accepts: F,
}

impl<'a, F: Fn(&Value) -> bool> ValueCollector<'a, F> {
    pub(super) fn new(
        column_count: usize,
        column_types: &'a [Option<uqa_sql::ast::ColumnType>],
        bytes: usize,
        control: uqa_core::memory::ProductionControl<'a>,
        accepts: F,
    ) -> Result<Self, SQLError> {
        control.check()?;
        let schema = RowSchema::with_internal_relation_types(
            uqa_sql::ast::InternalRelationId::allocate(),
            vec![None; 3],
        );
        Ok(Self {
            column_types,
            counts: (0..column_count)
                .map(|_| ColumnObservationCounts::default())
                .collect(),
            row_count: 0,
            rows: SpillBuffer::new(bytes / 8),
            writer: SpillBatchWriter::new(schema.clone()).map_err(physical_exec_error)?,
            schema,
            control,
            accepts,
        })
    }

    pub(super) fn record_row(
        &mut self,
        values: impl IntoIterator<Item = Value>,
    ) -> Result<(), SQLError> {
        self.control.check()?;
        let mut values = values.into_iter();
        for column in 0..self.counts.len() {
            let value = values.next().ok_or_else(projection_width)?;
            self.record(column, value)?;
        }
        if values.next().is_some() {
            return Err(projection_width());
        }
        add(&mut self.row_count, 1)
    }

    fn project(
        &mut self,
        store: &dyn DocumentStore,
        ids: &[uqa_core::DocId],
        fields: &[&str],
    ) -> Result<(), SQLError> {
        let mut failure = None;
        let result = store.for_each_fields_multi(ids, fields, &mut |_, values| {
            let result = self
                .control
                .check()
                .map_err(SQLError::from)
                .and_then(|()| self.record_row(values));
            if let Err(error) = result {
                failure = Some(error);
                return false;
            }
            true
        });
        if let Some(error) = failure {
            return Err(error);
        }
        result.map_err(storage)
    }

    pub(super) fn finish(
        mut self,
        bytes: usize,
        cancellation: &CancellationToken,
    ) -> Result<AnalyzeObservations, SQLError> {
        self.writer
            .finish(&mut self.rows)
            .map_err(physical_exec_error)?;
        let values = materialize_sorted_values(self.schema, self.rows, bytes, cancellation)?;
        Ok(AnalyzeObservations {
            row_count: self.row_count,
            counts: self.counts,
            values,
        })
    }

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
        let position = self
            .row_count
            .checked_sub(count.nulls)
            .and_then(|n| n.checked_sub(count.omitted))
            .and_then(|n| i64::try_from(n).ok())
            .ok_or_else(overflow)?;
        self.writer
            .push(
                &mut self.rows,
                PhysicalRow::from_values(vec![
                    Value::Int(i64::try_from(column).map_err(|_| overflow())?),
                    value,
                    Value::Int(position),
                ]),
            )
            .map_err(physical_exec_error)
    }
}

fn projection_width() -> SQLError {
    SQLError::Internal("ANALYZE projection changed its column count".into())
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
    let sources = snapshots.into_iter().map(|result| {
        result.map(|store| AnalyzeSource {
            store,
            sample: None,
        })
    });
    collect_relations(
        sources,
        columns,
        column_types,
        bytes,
        cancellation,
        control,
        accepts,
    )
}

pub fn collect_relations<'a>(
    sources: impl IntoIterator<Item = StorageBackendResult<AnalyzeSource<'a>>>,
    columns: &[String],
    column_types: &[Option<uqa_sql::ast::ColumnType>],
    bytes: usize,
    cancellation: &CancellationToken,
    control: uqa_core::memory::ProductionControl<'_>,
    accepts: impl Fn(&Value) -> bool,
) -> Result<AnalyzeObservations, SQLError> {
    cancellation.check()?;
    let fields = columns.iter().map(String::as_str).collect::<Vec<_>>();
    let mut collector = ValueCollector::new(columns.len(), column_types, bytes, control, accepts)?;
    for source in sources {
        let source = source.map_err(storage)?;
        source.visit_heap_batches(bytes, cancellation, control, |ids| {
            collector.project(source.store.as_ref(), ids, &fields)
        })?;
    }
    collector.finish(bytes, cancellation)
}

/// Read the same physical sample for column, index and extended statistics.
pub fn collect_reservoir(
    sample: &super::reservoir::ReservoirSample<'_>,
    columns: &[String],
    types: &[Option<uqa_sql::ColumnType>],
    bytes: usize,
    cancellation: &CancellationToken,
    control: uqa_core::memory::ProductionControl<'_>,
    accepts: impl Fn(&Value) -> bool,
) -> Result<AnalyzeObservations, SQLError> {
    let fields = columns.iter().map(String::as_str).collect::<Vec<_>>();
    let mut collector = ValueCollector::new(columns.len(), types, bytes, control, accepts)?;
    for (index, store) in sample.stores.iter().enumerate() {
        let mut ids = uqa_core::memory::ProductionVec::new(control);
        for id in sample.relation_ids(index) {
            ids.push_copy(id)?;
        }
        for page in ids.chunks(ROW_BATCH) {
            collector.project(store.as_ref(), page, &fields)?;
        }
    }
    collector.finish(bytes, cancellation)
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
        vec![0, 1, 2],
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

    /// Include the retained sample position for rank correlation.
    pub fn ranked(mut self) -> impl Iterator<Item = Result<(usize, Value, u64), SQLError>> {
        std::iter::from_fn(move || self.next_ranked())
    }

    fn next_ranked(&mut self) -> Option<Result<(usize, Value, u64), SQLError>> {
        if self.exhausted {
            return None;
        }
        if let Err(error) = self.cancellation.check() {
            self.exhausted = true;
            return Some(Err(error.into()));
        }
        match self.rows.as_mut()?.next()? {
            Ok(row) => Some((|| {
                let values: [Value; 3] =
                    row.row
                        .into_prefix(3)
                        .into_physical_values()
                        .try_into()
                        .map_err(|_| SQLError::Internal("invalid ANALYZE value width".into()))?;
                let [Value::Int(column), value, Value::Int(position)] = values else {
                    return Err(SQLError::Internal("invalid ANALYZE column identity".into()));
                };
                Ok((
                    usize::try_from(column).map_err(|_| overflow())?,
                    value,
                    u64::try_from(position).map_err(|_| overflow())?,
                ))
            })()),
            Err(error) => {
                self.exhausted = true;
                Some(Err(physical_exec_error(error)))
            }
        }
    }
}

impl Iterator for SortedColumnValues {
    type Item = Result<(usize, Value), SQLError>;
    fn next(&mut self) -> Option<Self::Item> {
        self.next_ranked()
            .map(|row| row.map(|(column, value, _)| (column, value)))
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
