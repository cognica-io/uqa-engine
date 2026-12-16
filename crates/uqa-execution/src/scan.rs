//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Scan operators.
//!
//! [`TableScan`] pulls rows from any [`RowSource`] in fixed-size
//! batches. The trait is the integration seam: the engine implements
//! it over its in-memory and SQLite-backed table state, the FDW layer
//! implements it over `MemoryHandler` / `DuckDBHandler` /
//! `ArrowHandler`, and tests can implement it directly over an
//! in-memory `Vec<ResultRow>`.

use crate::batch::{Batch, PhysicalRow, RowSchema, DEFAULT_BATCH_SIZE};
use crate::physical::{BackwardScanSupport, ExecResult, PhysicalOperator, PhysicalOrder};
use crate::RowSchemaExecution;
use uqa_sql::ast::ColumnType;
use uqa_sql::ResultRow;

/// Source of rows feeding a [`TableScan`]. Implementors typically own
/// a snapshot of the underlying table or external relation; the scan
/// operator holds the source as a boxed trait object so callers can
/// mix and match implementations across one query.
pub trait RowSource: Send {
    /// Stable column order for the rows produced by [`Self::next_row`].
    fn schema(&self) -> &[String];

    /// Native batch reads preserve the SQL evaluation and first-error order of consecutive single-row reads when the caller consumes the complete input. Custom sources must establish this before opting in.
    fn supports_batched_consumption(&self) -> bool {
        false
    }

    /// Optional non-identity schema used by positional sources. This carries
    /// hidden lookup aliases and slot remaps that cannot be represented by the
    /// legacy column-name slice.
    fn physical_schema(&self) -> Option<&RowSchema> {
        None
    }

    /// Estimated total rows available from this source.
    fn estimated_cardinality(&self) -> Option<u64> {
        None
    }

    /// Leading row order guaranteed by the source.
    fn output_ordering(&self) -> &[PhysicalOrder] {
        &[]
    }

    /// Pull the next row. Returns `None` when the source is exhausted.
    fn next_row(&mut self) -> ExecResult<Option<ResultRow>>;

    /// Pull up to `max_rows` without forcing batch-capable sources through a
    /// row-at-a-time lock or backend call. The default preserves compatibility
    /// for iterator-like sources.
    fn next_batch(&mut self, max_rows: usize) -> ExecResult<Vec<ResultRow>> {
        let mut rows = Vec::with_capacity(max_rows);
        while rows.len() < max_rows {
            match self.next_row()? {
                Some(row) => rows.push(row),
                None => break,
            }
        }
        Ok(rows)
    }

    /// Pull a positional batch directly. Backend-native sources override this
    /// to avoid constructing named maps at the scan boundary; compatibility
    /// sources are converted exactly once here.
    fn next_physical_batch(&mut self, max_rows: usize) -> ExecResult<Vec<PhysicalRow>> {
        let schema = RowSchema::new(self.schema().to_vec());
        self.next_batch(max_rows).map(|rows| {
            rows.into_iter()
                .map(|row| PhysicalRow::from_result_row(&schema, row))
                .collect()
        })
    }

    /// Transfer a complete scan to a spill buffer when the source can reuse its physical batch sizing. An unsupported source declines before advancing.
    fn collect_spill(
        &mut self,
        _buffer: &mut crate::SpillBuffer,
        _schema: &RowSchema,
    ) -> ExecResult<bool> {
        Ok(false)
    }

    /// Feed backend-native projected rows directly to an aggregate. Sources
    /// that cannot preserve their normal filter and virtual-column semantics
    /// return `false` without advancing their cursor.
    fn consume_into_aggregate(
        &mut self,
        _executor: &mut dyn crate::relational::AggregateExecutor,
    ) -> ExecResult<bool> {
        Ok(false)
    }

    /// Consume the complete source into the native public accumulator without transferring temporary row ownership. Unsupported sources decline before advancing their cursor.
    fn collect_materialized(
        &mut self,
        _sink: &mut crate::query::output::MaterializedResultSink<'_>,
    ) -> ExecResult<bool> {
        Ok(false)
    }
}

/// In-memory source from a precomputed `Vec<ResultRow>`. Useful for
/// tests and for materialising CTE bodies.
pub struct VecSource {
    schema: Vec<String>,
    physical_schema: RowSchema,
    rows: std::vec::IntoIter<ResultRow>,
}

/// In-memory positional source that preserves a structured [`RowSchema`] and shared physical row fragments without round-tripping through named maps.
pub struct PhysicalVecSource {
    schema: RowSchema,
    rows: std::vec::IntoIter<PhysicalRow>,
}

/// Physical scan over a fallible row iterator. Unlike [`VecSource`], this
/// adapter preserves producer backpressure and late errors without requiring a
/// cardinality-sized staging vector.
pub struct RowIteratorScan<'a> {
    schema: RowSchema,
    rows: Box<dyn Iterator<Item = ExecResult<ResultRow>> + Send + 'a>,
    exhausted: bool,
}

/// Physical scan over a fallible positional-row iterator. This is the native
/// adapter for producers whose output can contain duplicate or unnamed SQL
/// columns and therefore cannot be represented by [`ResultRow`].
pub struct PhysicalRowIteratorScan<'a> {
    ordering: Vec<PhysicalOrder>,
    schema: RowSchema,
    rows: crate::SQLRowStream<'a, PhysicalRow>,
    batch_size: std::num::NonZeroUsize,
    exhausted: bool,
    memory: Option<uqa_core::memory::MemoryReservation>,
}

impl<'a> RowIteratorScan<'a> {
    pub fn new(
        schema: Vec<String>,
        rows: Box<dyn Iterator<Item = ExecResult<ResultRow>> + Send + 'a>,
    ) -> Self {
        Self {
            schema: RowSchema::new(schema),
            rows,
            exhausted: false,
        }
    }

    pub fn with_types(
        schema: Vec<String>,
        types: Vec<Option<ColumnType>>,
        rows: Box<dyn Iterator<Item = ExecResult<ResultRow>> + Send + 'a>,
    ) -> Self {
        Self {
            schema: RowSchema::with_types(schema, types),
            rows,
            exhausted: false,
        }
    }

    pub fn with_row_schema(
        schema: RowSchema,
        rows: Box<dyn Iterator<Item = ExecResult<ResultRow>> + Send + 'a>,
    ) -> Self {
        Self {
            schema,
            rows,
            exhausted: false,
        }
    }
}

impl PhysicalOperator for RowIteratorScan<'_> {
    fn row_schema(&self) -> &RowSchema {
        &self.schema
    }

    fn supports_batched_consumption(&self) -> bool {
        true
    }

    fn open(&mut self) -> ExecResult<()> {
        self.exhausted = false;
        Ok(())
    }

    fn next(&mut self) -> ExecResult<Option<Batch>> {
        self.next_with_demand(
            std::num::NonZeroUsize::new(DEFAULT_BATCH_SIZE).expect("nonempty scan batch"),
        )
    }

    fn next_with_demand(&mut self, demand: std::num::NonZeroUsize) -> ExecResult<Option<Batch>> {
        if self.exhausted {
            return Ok(None);
        }
        let mut batch = Vec::with_capacity(DEFAULT_BATCH_SIZE.min(demand.get()));
        while batch.len() < DEFAULT_BATCH_SIZE.min(demand.get()) {
            match self.rows.next() {
                Some(Ok(row)) => batch.push(row),
                Some(Err(error)) => return Err(error),
                None => {
                    self.exhausted = true;
                    break;
                }
            }
        }
        if batch.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Batch::new(self.schema.clone(), batch)))
        }
    }

    fn close(&mut self) -> ExecResult<()> {
        self.exhausted = true;
        Ok(())
    }
}

impl<'a> PhysicalRowIteratorScan<'a> {
    pub(crate) fn retain_order(
        &mut self,
        order: uqa_core::memory::Produced<Vec<PhysicalOrder>>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) {
        let (ordering, memory) = order.into_parts();
        self.memory = control.combine(self.memory.take(), memory);
        self.ordering = ordering;
    }

    pub fn new(
        schema: RowSchema,
        rows: Box<dyn Iterator<Item = ExecResult<PhysicalRow>> + Send + 'a>,
    ) -> Self {
        Self::from_stream(
            schema,
            crate::SQLRowStream::new(
                rows.map(|row| row.map_err(crate::physical::physical_exec_error)),
            ),
        )
    }

    pub fn from_stream(schema: RowSchema, rows: crate::SQLRowStream<'a, PhysicalRow>) -> Self {
        Self {
            ordering: Vec::new(),
            schema,
            rows,
            batch_size: std::num::NonZeroUsize::new(DEFAULT_BATCH_SIZE)
                .expect("default scan batch is nonempty"),
            exhausted: false,
            memory: None,
        }
    }

    pub(crate) fn from_stream_with_control(
        schema: RowSchema,
        mut rows: crate::SQLRowStream<'a, PhysicalRow>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Box<Self>, uqa_sql::SQLError> {
        let memory = control
            .reserve(size_of::<Self>())
            .map_err(|error| rows.fail(error.into()))?;
        Ok(Box::new(Self {
            memory,
            ..Self::from_stream(schema, rows)
        }))
    }

    /// Limit retained producer values when individual rows may exceed the consumer's work allowance.
    pub fn with_batch_size(mut self, size: std::num::NonZeroUsize) -> Self {
        self.batch_size = size;
        self
    }
}

impl PhysicalOperator for PhysicalRowIteratorScan<'_> {
    fn output_ordering(&self) -> &[PhysicalOrder] {
        &self.ordering
    }

    fn row_schema(&self) -> &RowSchema {
        &self.schema
    }

    fn supports_batched_consumption(&self) -> bool {
        true
    }

    fn backward_scan_support(&self) -> BackwardScanSupport {
        BackwardScanSupport::Materialize
    }

    fn open(&mut self) -> ExecResult<()> {
        self.exhausted = false;
        Ok(())
    }

    fn next(&mut self) -> ExecResult<Option<Batch>> {
        self.next_with_demand(
            std::num::NonZeroUsize::new(self.batch_size.get()).expect("nonempty scan batch"),
        )
    }

    fn next_with_demand(&mut self, demand: std::num::NonZeroUsize) -> ExecResult<Option<Batch>> {
        if self.exhausted {
            return Ok(None);
        }
        let mut batch = Vec::with_capacity(self.batch_size.get().min(demand.get()));
        while batch.len() < self.batch_size.get().min(demand.get()) {
            match self.rows.next() {
                Some(Ok(row)) => batch.push(row),
                Some(Err(error)) => return Err(error.into()),
                None => {
                    self.exhausted = true;
                    break;
                }
            }
        }
        if batch.is_empty() {
            Ok(None)
        } else {
            Ok(Some(Batch::from_physical_rows(self.schema.clone(), batch)))
        }
    }

    fn close(&mut self) -> ExecResult<()> {
        self.exhausted = true;
        self.rows.close().map_err(Into::into)
    }
}

impl VecSource {
    pub fn new(schema: Vec<String>, rows: Vec<ResultRow>) -> Self {
        let physical_schema = RowSchema::from_named_columns(schema.clone());
        Self {
            schema,
            physical_schema,
            rows: rows.into_iter(),
        }
    }

    pub fn with_row_schema(physical_schema: RowSchema, rows: Vec<ResultRow>) -> Self {
        Self {
            schema: physical_schema.columns().to_vec(),
            physical_schema,
            rows: rows.into_iter(),
        }
    }

    pub fn with_types(
        schema: Vec<String>,
        types: Vec<Option<ColumnType>>,
        rows: Vec<ResultRow>,
    ) -> Self {
        let physical_schema = RowSchema::with_types(schema.clone(), types);
        Self {
            schema,
            physical_schema,
            rows: rows.into_iter(),
        }
    }
}

impl RowSource for VecSource {
    fn schema(&self) -> &[String] {
        &self.schema
    }

    fn supports_batched_consumption(&self) -> bool {
        true
    }

    fn physical_schema(&self) -> Option<&RowSchema> {
        Some(&self.physical_schema)
    }

    fn estimated_cardinality(&self) -> Option<u64> {
        u64::try_from(self.rows.len()).ok()
    }

    fn next_row(&mut self) -> ExecResult<Option<ResultRow>> {
        Ok(self.rows.next())
    }
}

impl PhysicalVecSource {
    pub fn new(schema: RowSchema, rows: Vec<PhysicalRow>) -> Self {
        Self {
            schema,
            rows: rows.into_iter(),
        }
    }
}

impl RowSource for PhysicalVecSource {
    fn schema(&self) -> &[String] {
        self.schema.columns()
    }

    fn supports_batched_consumption(&self) -> bool {
        true
    }

    fn physical_schema(&self) -> Option<&RowSchema> {
        Some(&self.schema)
    }

    fn estimated_cardinality(&self) -> Option<u64> {
        u64::try_from(self.rows.len()).ok()
    }

    fn next_row(&mut self) -> ExecResult<Option<ResultRow>> {
        Ok(self
            .rows
            .next()
            .map(|row| self.schema.view(&row).to_result_row()))
    }

    fn next_physical_batch(&mut self, max_rows: usize) -> ExecResult<Vec<PhysicalRow>> {
        Ok(self.rows.by_ref().take(max_rows).collect())
    }
}

/// `TableScan`: a leaf operator that drains its [`RowSource`].
///
/// Emits batches of at most [`DEFAULT_BATCH_SIZE`] rows. Idempotent
/// `open` / `close` so the operator can be re-opened in tests.
pub struct TableScan {
    source: Option<Box<dyn RowSource>>,
    schema: RowSchema,
    ordering: Vec<PhysicalOrder>,
    estimated_cardinality: Option<u64>,
    exhausted: bool,
    _memory: Option<uqa_core::memory::MemoryReservation>,
}

impl TableScan {
    pub(crate) fn boxed_with_control(
        source: Box<dyn RowSource>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Box<Self>, uqa_sql::SQLError> {
        use uqa_core::memory::ProductionVec;
        control.check()?;
        let schema = match source.physical_schema() {
            Some(schema) => schema.clone(),
            None => {
                let mut columns = ProductionVec::new(*control);
                for column in source.schema() {
                    columns.push_produced(control.copy_text(column)?)?;
                }
                RowSchema::new_with_control(columns.finish()?, control)?
            }
        };
        let mut ordering = ProductionVec::new(*control);
        for order in source.output_ordering() {
            ordering.push_produced(control.finish(order.clone(), control.empty_reservation())?)?;
        }
        let (ordering, memory) = ordering.finish()?.into_parts();
        let memory = control.combine(memory, control.reserve(size_of::<Self>())?);
        let estimated_cardinality = source.estimated_cardinality();
        Ok(Box::new(Self {
            source: Some(source),
            schema,
            ordering,
            estimated_cardinality,
            exhausted: false,
            _memory: memory,
        }))
    }

    pub fn new(source: Box<dyn RowSource>) -> Self {
        let schema = source
            .physical_schema()
            .cloned()
            .unwrap_or_else(|| RowSchema::new(source.schema().to_vec()));
        let ordering = source.output_ordering().to_vec();
        let estimated_cardinality = source.estimated_cardinality();
        Self {
            source: Some(source),
            schema,
            ordering,
            estimated_cardinality,
            exhausted: false,
            _memory: None,
        }
    }

    pub fn from_rows(schema: Vec<String>, rows: Vec<ResultRow>) -> Self {
        Self::new(Box::new(VecSource::new(schema, rows)))
    }

    pub fn from_typed_rows(
        schema: Vec<String>,
        types: Vec<Option<ColumnType>>,
        rows: Vec<ResultRow>,
    ) -> Self {
        Self::new(Box::new(VecSource::with_types(schema, types, rows)))
    }

    pub fn from_rows_with_schema(schema: RowSchema, rows: Vec<ResultRow>) -> Self {
        Self::new(Box::new(VecSource::with_row_schema(schema, rows)))
    }

    pub fn from_physical_rows(schema: RowSchema, rows: Vec<PhysicalRow>) -> Self {
        Self::new(Box::new(PhysicalVecSource::new(schema, rows)))
    }
}

impl PhysicalOperator for TableScan {
    fn row_schema(&self) -> &RowSchema {
        &self.schema
    }

    fn supports_batched_consumption(&self) -> bool {
        self.source
            .as_ref()
            .is_some_and(|source| source.supports_batched_consumption())
    }

    fn estimated_cardinality(&self) -> Option<u64> {
        self.estimated_cardinality
    }

    fn output_ordering(&self) -> &[PhysicalOrder] {
        &self.ordering
    }

    fn backward_scan_support(&self) -> BackwardScanSupport {
        BackwardScanSupport::Materialize
    }

    fn consume_into_aggregate(
        &mut self,
        executor: &mut dyn crate::relational::AggregateExecutor,
    ) -> ExecResult<bool> {
        let Some(source) = self.source.as_mut() else {
            return Ok(false);
        };
        source.consume_into_aggregate(executor)
    }

    fn collect_materialized(
        &mut self,
        sink: &mut crate::query::output::MaterializedResultSink<'_>,
    ) -> ExecResult<bool> {
        let Some(source) = self.source.as_mut() else {
            return Ok(false);
        };
        let complete = source.collect_materialized(sink)?;
        self.exhausted |= complete;
        Ok(complete)
    }

    fn collect_spill(
        &mut self,
        buffer: &mut crate::SpillBuffer,
        schema: &RowSchema,
    ) -> ExecResult<bool> {
        if self.exhausted {
            return Ok(true);
        }
        let Some(source) = self.source.as_mut() else {
            return Ok(true);
        };
        self.exhausted = source.collect_spill(buffer, schema)?;
        Ok(self.exhausted)
    }

    fn open(&mut self) -> ExecResult<()> {
        self.exhausted = false;
        Ok(())
    }

    fn next(&mut self) -> ExecResult<Option<Batch>> {
        self.next_with_demand(
            std::num::NonZeroUsize::new(DEFAULT_BATCH_SIZE).expect("nonempty scan batch"),
        )
    }

    fn next_with_demand(&mut self, demand: std::num::NonZeroUsize) -> ExecResult<Option<Batch>> {
        if self.exhausted {
            return Ok(None);
        }
        let Some(src) = self.source.as_mut() else {
            return Ok(None);
        };
        let buf = src.next_physical_batch(DEFAULT_BATCH_SIZE.min(demand.get()))?;
        if buf.is_empty() {
            self.exhausted = true;
            return Ok(None);
        }
        Ok(Some(Batch::from_physical_rows(self.schema.clone(), buf)))
    }

    fn close(&mut self) -> ExecResult<()> {
        self.source = None;
        self.exhausted = true;
        Ok(())
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::physical::run_to_rows;
    use uqa_core::Value;

    fn row<const N: usize>(pairs: [(&str, Value); N]) -> ResultRow {
        pairs.into_iter().map(|(k, v)| (k.to_string(), v)).collect()
    }

    #[test]
    fn table_scan_drains_source() {
        let rows = vec![
            row([("id", Value::Int(1)), ("name", Value::Str("a".into()))]),
            row([("id", Value::Int(2)), ("name", Value::Str("b".into()))]),
        ];
        let mut scan = TableScan::from_rows(vec!["id".into(), "name".into()], rows);
        let (cols, rows) = run_to_rows(&mut scan).unwrap();
        assert_eq!(cols, vec!["id", "name"]);
        assert_eq!(rows.len(), 2);
    }

    #[test]
    fn table_scan_empty_source_returns_no_batch() {
        let mut scan = TableScan::from_rows(vec!["id".into()], Vec::new());
        let (_cols, rows) = run_to_rows(&mut scan).unwrap();
        assert_eq!(rows.len(), 0);
    }

    #[test]
    fn iterator_scan_propagates_a_late_producer_error() {
        let rows = vec![
            Ok(row([("id", Value::Int(1))])),
            Err(crate::ExecError::Other("late producer failure".into())),
        ];
        let mut scan = RowIteratorScan::new(vec!["id".into()], Box::new(rows.into_iter()));
        let error = run_to_rows(&mut scan).unwrap_err();
        assert!(error.to_string().contains("late producer failure"));
    }
}
