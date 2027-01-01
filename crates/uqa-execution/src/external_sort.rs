//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Byte-bounded external merge sort.
//!
//! Input is divided into stable sorted runs whose exact spill encoding stays
//! within `work_mem_bytes` (except for one indivisible oversized row). This is
//! a hard bound on retained encoded row/run bytes, not Rust allocator resident
//! bytes. Runs are written through [`crate::spill::SpillBuffer`], then merged
//! with a fixed fan-in. Merge reader/heap overhead is therefore constant: at
//! most [`EXTERNAL_SORT_MERGE_FAN_IN`] decoded rows plus one byte-bounded output
//! buffer, independent of the total run count.

use std::cmp::Ordering;
use std::path::PathBuf;

use uqa_core::memory::{MemoryReservation, ProductionControl};
use uqa_core::Value;
use uqa_sql::expr::enums::EnumComparisonState;

use crate::batch::{Batch, PhysicalRow, RowSchema};
use crate::physical::{ExecError, ExecResult, PhysicalOperator, PhysicalOrder};
use crate::relational::{PreparedSortKeys, SharedExpressionEvaluator, SortKey, SortTerm};
use crate::relational::{SortComparison, SortComparisonDomain};
use crate::spill::{EncodedBatchSizer, SpillBatchWriter, SpillBuffer, SpillDrain, SpillFileArena};

mod comparison;
mod construction;
mod runs;
use runs::RunList;
mod top_k;
use comparison::compare_records;
pub(crate) use comparison::SortInput;

/// Maximum number of input runs opened by one merge operation.
pub const EXTERNAL_SORT_MERGE_FAN_IN: usize = 16;

#[cfg(test)]
fn run_schema(source_width: usize, key_count: usize) -> RowSchema {
    construction::run_schema(source_width, key_count, &ProductionControl::uncontrolled()).unwrap()
}

/// Physical external sort with stable SQL ordering and optional global top-K.
pub struct ExternalSort<'a> {
    child: Box<dyn PhysicalOperator + 'a>,
    keys: PreparedSortKeys,
    evaluator: SharedExpressionEvaluator<'a>,
    comparison_states: Vec<EnumComparisonState>,
    key_types: crate::relational::SortKeyTypes,
    comparison_domain: SortComparisonDomain,
    physical_key_slots: Vec<usize>,
    cancellation: Option<uqa_core::CancellationToken>,
    keep: Option<usize>,
    work_mem_bytes: usize,
    spill_directory: Option<PathBuf>,
    schema: RowSchema,
    output_slot: crate::batch::TupleSlot,
    input_slots: Vec<usize>,
    run_schema: RowSchema,
    ordering: Vec<PhysicalOrder>,
    output: Option<SpillDrain>,
    groups: Option<Box<comparison::PrefixGroups>>,
    observation: Option<crate::query::measurement::ScanObservation>,
    initial_run_count: usize,
    merge_pass_count: usize,
    _memory: Option<MemoryReservation>,
}

impl<'a> ExternalSort<'a> {
    /// Sort keys are bound against the child's declared row types, as projections and filters bind their expressions, so a key that nests a catalog function resolves it by its argument types rather than by the runtime values.
    pub fn new(
        child: Box<dyn PhysicalOperator + 'a>,
        keys: Vec<SortKey>,
        evaluator: SharedExpressionEvaluator<'a>,
        keep: Option<usize>,
        work_mem_bytes: usize,
    ) -> Self {
        let keys = PreparedSortKeys::bind_owned(keys, child.row_schema(), evaluator.as_ref());
        let layout = construction::SortLayout::new(
            child.row_schema(),
            &keys,
            evaluator.as_ref(),
            SortComparisonDomain::SQLOrdering,
            &ProductionControl::uncontrolled(),
        )
        .expect("ordinary external sort layout");
        Self::from_layout(
            child,
            keys,
            evaluator,
            keep,
            work_mem_bytes,
            layout,
            &ProductionControl::uncontrolled(),
        )
    }

    pub(crate) fn new_with_control<E: std::borrow::Borrow<crate::ScalarExpr>>(
        child: Box<dyn PhysicalOperator + 'a>,
        keys: impl IntoIterator<Item = SortTerm<E>>,
        evaluator: SharedExpressionEvaluator<'a>,
        keep: Option<usize>,
        work_mem_bytes: usize,
        order: impl Into<SortInput>,
        control: &ProductionControl<'_>,
    ) -> Result<Box<Self>, uqa_sql::SQLError> {
        let order = order.into();
        let (child, (keys, layout, groups)) =
            crate::physical::construction::OperatorBuild::run(child, |input| {
                let keys = PreparedSortKeys::bind_with_control(
                    keys,
                    input.row_schema(),
                    evaluator.as_ref(),
                    control,
                )?;
                let mut layout = construction::SortLayout::new(
                    input.row_schema(),
                    &keys,
                    evaluator.as_ref(),
                    order.domain,
                    control,
                )?;
                let groups = order.groups(control)?;
                layout.memory =
                    control.combine(layout.memory.take(), control.reserve(size_of::<Self>())?);
                Ok((keys, layout, groups))
            })?;
        let mut sort = Self::from_layout(
            child,
            keys,
            evaluator,
            keep,
            work_mem_bytes,
            layout,
            control,
        );
        sort.groups = groups;
        Ok(Box::new(sort))
    }

    fn from_layout(
        child: Box<dyn PhysicalOperator + 'a>,
        keys: PreparedSortKeys,
        evaluator: SharedExpressionEvaluator<'a>,
        keep: Option<usize>,
        work_mem_bytes: usize,
        layout: construction::SortLayout,
        control: &ProductionControl<'_>,
    ) -> Self {
        Self {
            child,
            comparison_states: layout.comparison_states,
            _memory: layout.memory,
            keys,
            evaluator,
            comparison_domain: layout.domain,
            physical_key_slots: Vec::new(),
            cancellation: None,
            key_types: crate::relational::SortKeyTypes::new(control),
            keep,
            work_mem_bytes,
            spill_directory: None,
            output_slot: crate::batch::TupleSlot::minimal(layout.schema.len()),
            schema: layout.schema,
            input_slots: layout.input_slots,
            run_schema: layout.run_schema,
            ordering: layout.ordering,
            output: None,
            groups: None,
            observation: None,
            initial_run_count: 0,
            merge_pass_count: 0,
        }
    }

    /// Place sort runs in a caller-selected temporary-data directory.
    pub fn with_spill_directory(mut self, directory: impl Into<PathBuf>) -> Self {
        self.spill_directory = Some(directory.into());
        self
    }

    pub(crate) fn observe_method(
        &mut self,
        observation: Option<&crate::query::measurement::ScanObservation>,
    ) {
        self.observation = observation.cloned();
    }

    pub fn initial_run_count(&self) -> usize {
        self.initial_run_count
    }

    pub fn merge_pass_count(&self) -> usize {
        self.merge_pass_count
    }

    fn create_run_buffer(&self, arena: &SpillFileArena) -> SpillBuffer {
        self.spill_directory
            .as_ref()
            .map_or_else(
                || SpillBuffer::new(self.work_mem_bytes),
                |directory| SpillBuffer::new_in(self.work_mem_bytes, directory),
            )
            .with_arena(arena)
    }

    fn build_initial_runs(&mut self) -> ExecResult<RunList> {
        let arena = SpillFileArena::new(self.spill_directory.clone());
        let mut sequence = 0_u64;
        let mut pending = Vec::new();
        let mut pending_size = EncodedBatchSizer::new(&self.run_schema)?;
        let mut top_k_heap = false;
        let mut runs = RunList::new(
            arena.clone(),
            self.run_schema.clone(),
            self.spill_directory.clone(),
        );

        let mut batch = crate::physical::demand::PendingRows::default();
        while let Some(row) = self.next_input(&mut batch)? {
            let mut key_values = self.capture_keys(self.child.row_schema(), &row)?;
            let record_sequence = sequence;
            key_values.push(Value::Bytes(record_sequence.to_be_bytes().to_vec()));
            let record = DecoratedRow {
                row: row
                    .project_slots(&self.input_slots)
                    .append_values(key_values),
                sequence,
            };
            sequence = sequence
                .checked_add(1)
                .ok_or_else(|| ExecError::Other("external sort input sequence overflow".into()))?;
            if !top_k_heap
                && self
                    .run_limit()
                    .is_some_and(|keep| keep > 0 && pending.len() == keep)
            {
                top_k::heapify(&mut pending, &self.comparison(), self.input_slots.len())?;
                top_k_heap = true;
            }
            if self.retain_top_candidate(&mut pending, &mut pending_size, &record)? {
                continue;
            }
            let mut candidate_size = pending_size;
            candidate_size.append(&record.row)?;
            let would_exceed = candidate_size.bytes() > self.work_mem_bytes;

            if would_exceed && !pending.is_empty() {
                if let Some(run) = self.finish_run(std::mem::take(&mut pending), true, &arena)? {
                    runs.push(run)?;
                }
                pending_size = EncodedBatchSizer::new(&self.run_schema)?;
                top_k_heap = false;
                candidate_size = pending_size;
                candidate_size.append(&record.row)?;
            }

            pending.push(record);
            pending_size = candidate_size;

            // One row is indivisible. Flush it immediately when it alone is
            // larger than work_mem so no additional row joins it in memory.
            if pending_size.bytes() > self.work_mem_bytes {
                if let Some(run) = self.finish_run(std::mem::take(&mut pending), true, &arena)? {
                    runs.push(run)?;
                }
                pending_size = EncodedBatchSizer::new(&self.run_schema)?;
                top_k_heap = false;
            }
        }

        let force_spill = runs.len() != 0;
        if let Some(run) = self.finish_run(pending, force_spill, &arena)? {
            runs.push(run)?;
        }
        Ok(runs)
    }

    fn finish_run(
        &self,
        records: Vec<DecoratedRow>,
        force_spill: bool,
        arena: &SpillFileArena,
    ) -> ExecResult<Option<SortedRun>> {
        let mut records = records;
        uqa_core::ordering::sort_by_with_control(
            &mut records,
            &mut || Ok(()),
            |left, right, _| {
                compare_records(&self.comparison(), self.input_slots.len(), left, right)
            },
        )?;
        if let Some(keep) = self.run_limit() {
            records.truncate(keep);
        }
        if records.is_empty() {
            return Ok(None);
        }

        let mut buffer = self.create_run_buffer(arena);
        let mut writer = SpillBatchWriter::new(self.run_schema.clone())?;
        for record in records {
            writer.push(&mut buffer, record.row)?;
        }
        writer.finish(&mut buffer)?;
        if force_spill {
            buffer.spill_pending()?;
        }
        Ok(Some(SortedRun { buffer }))
    }

    fn collapse_runs(&mut self, mut runs: RunList) -> ExecResult<Option<SortedRun>> {
        while runs.len() > 1 {
            let arena = SpillFileArena::new(self.spill_directory.clone());
            self.merge_pass_count = self.merge_pass_count.checked_add(1).ok_or_else(|| {
                ExecError::Other("external sort merge-pass count overflow".into())
            })?;
            let mut inputs = runs.into_reader()?;
            let mut merged = RunList::new(
                arena.clone(),
                self.run_schema.clone(),
                self.spill_directory.clone(),
            );
            loop {
                let mut group = Vec::with_capacity(EXTERNAL_SORT_MERGE_FAN_IN);
                for _ in 0..EXTERNAL_SORT_MERGE_FAN_IN {
                    let Some(run) = inputs.next()? else { break };
                    group.push(run);
                }
                if group.is_empty() {
                    break;
                }
                merged.push(merge_group(
                    group,
                    &self.comparison(),
                    self.run_limit(),
                    self.create_run_buffer(&arena),
                    &self.run_schema,
                    self.input_slots.len(),
                )?)?;
            }
            runs = merged;
        }
        runs.into_reader()?.next()
    }

    /// The SQL terms resolved by the sort when opened. Windows use the same equality for partition boundaries and peers.
    pub(crate) fn key_types(&self) -> &crate::relational::SortKeyTypes {
        &self.key_types
    }

    fn build_final_run(&mut self) -> ExecResult<Option<SortedRun>> {
        self.output = None;
        if let Some(cancellation) = &self.cancellation {
            cancellation.check().map_err(uqa_sql::SQLError::Cancelled)?;
        }
        if self.comparison_domain == SortComparisonDomain::Physical {
            self.key_types.clear();
        } else {
            self.key_types
                .resolve(&self.keys, &self.schema, self.evaluator.as_ref())?;
        }
        for state in &mut self.comparison_states {
            *state = EnumComparisonState::default();
        }
        self.initial_run_count = 0;
        self.merge_pass_count = 0;
        if let Some(groups) = &mut self.groups {
            groups.clear();
            groups.remaining = self.keep;
        }
        self.child.open()?;
        self.sort_group()
    }

    fn sort_group(&mut self) -> ExecResult<Option<SortedRun>> {
        if self.run_limit() == Some(0) {
            return Ok(None);
        }
        let runs = self.build_initial_runs()?;
        self.initial_run_count = self
            .initial_run_count
            .checked_add(runs.len())
            .ok_or_else(|| ExecError::Other("external sort run count overflow".into()))?;
        let output = self.collapse_runs(runs)?;
        if let Some(observation) = &self.observation {
            use uqa_sql::result::explain::SortMethod;
            observation.sorted(if self.merge_pass_count == 0 {
                SortMethod::Heap
            } else {
                SortMethod::ExternalMerge
            });
        }
        if let Some((remaining, run)) = self
            .groups
            .as_mut()
            .and_then(|groups| groups.remaining.as_mut())
            .zip(output.as_ref())
        {
            *remaining = remaining.checked_sub(run.buffer.rows()).ok_or_else(|| {
                ExecError::Other("incremental sort exceeded its row bound".into())
            })?;
        }
        Ok(output)
    }

    fn run_limit(&self) -> Option<usize> {
        self.groups
            .as_ref()
            .map_or(self.keep, |groups| groups.remaining)
    }

    /// Retain the final sorted run as a replayable [`crate::spill::SharedSpill`] without writing a second full copy.
    pub(crate) fn into_sorted_shared_spill(
        mut self,
    ) -> ExecResult<Option<crate::spill::SharedSpill>> {
        let final_run = self.build_final_run()?;
        let _ = self.child.close();
        let Some(final_run) = final_run else {
            return Ok(None);
        };
        Ok(Some(final_run.buffer.into_shared(self.run_schema)?))
    }
}

impl PhysicalOperator for ExternalSort<'_> {
    fn row_schema(&self) -> &RowSchema {
        &self.schema
    }

    fn supports_batched_consumption(&self) -> bool {
        // An incremental sort may still need to evaluate the next group.
        self.groups.is_none()
    }

    fn output_ordering(&self) -> &[PhysicalOrder] {
        &self.ordering
    }

    fn backward_scan_support(&self) -> crate::BackwardScanSupport {
        crate::BackwardScanSupport::Materialize
    }

    fn open(&mut self) -> ExecResult<()> {
        let Some(mut final_run) = self.build_final_run()? else {
            return Ok(());
        };
        self.output = Some(final_run.buffer.drain()?);
        Ok(())
    }

    fn next(&mut self) -> ExecResult<Option<Batch>> {
        loop {
            let Some(output) = self.output.as_mut() else {
                return Ok(None);
            };
            let Some(batch) = output.next().transpose()? else {
                self.output = None;
                if self.groups.as_mut().is_some_and(|groups| groups.advance()) {
                    if let Some(mut run) = self.sort_group()? {
                        self.output = Some(run.buffer.drain()?);
                    }
                    continue;
                }
                return Ok(None);
            };
            validate_run_batch(&batch, &self.run_schema)?;
            if batch.rows.is_empty() {
                continue;
            }
            let rows = batch
                .rows
                .into_iter()
                .map(|row| {
                    row.into_prefix(self.input_slots.len())
                        .with_tuple_slot(&self.output_slot)
                })
                .collect();
            return Ok(Some(Batch::from_physical_rows(self.schema.clone(), rows)));
        }
    }

    fn close(&mut self) -> ExecResult<()> {
        self.output = None;
        if let Some(groups) = &mut self.groups {
            groups.clear();
        }
        self.child.close()
    }
}

struct SortedRun {
    buffer: SpillBuffer,
}

struct DecoratedRow {
    row: PhysicalRow,
    sequence: u64,
}

fn decode_record(
    schema: &RowSchema,
    row: PhysicalRow,
    source_width: usize,
    expected_key_count: usize,
) -> ExecResult<DecoratedRow> {
    let sequence_position = source_width
        .checked_add(expected_key_count)
        .ok_or_else(|| ExecError::Other("external sort run width overflow".into()))?;
    if schema.physical_width() != sequence_position.saturating_add(1) {
        return Err(ExecError::Other(format!(
            "invalid external sort run key count: expected {expected_key_count}"
        )));
    }
    for index in source_width..sequence_position {
        if row.value(index).is_none() {
            return Err(ExecError::Other(format!(
                "external sort run is missing key {}",
                index - source_width
            )));
        }
    }
    let sequence = match row.value(sequence_position) {
        Some(Value::Bytes(bytes)) if bytes.len() == std::mem::size_of::<u64>() => {
            let bytes: [u8; 8] = bytes
                .as_slice()
                .try_into()
                .map_err(|_| ExecError::Other("invalid external sort run sequence width".into()))?;
            u64::from_be_bytes(bytes)
        }
        _ => {
            return Err(ExecError::Other(
                "invalid external sort run sequence".into(),
            ))
        }
    };
    Ok(DecoratedRow { row, sequence })
}

fn validate_run_batch(batch: &Batch, expected: &RowSchema) -> ExecResult<()> {
    if &batch.schema == expected {
        Ok(())
    } else {
        Err(ExecError::Other(format!(
            "invalid external sort run schema: expected {:?}, got {:?}",
            expected.columns(),
            batch.schema.columns()
        )))
    }
}

struct MergeCursor {
    batches: SpillDrain,
    rows: std::vec::IntoIter<PhysicalRow>,
    schema: RowSchema,
    source_width: usize,
    key_count: usize,
}

impl MergeCursor {
    fn new(
        mut buffer: SpillBuffer,
        schema: RowSchema,
        source_width: usize,
        key_count: usize,
    ) -> ExecResult<Self> {
        Ok(Self {
            batches: buffer.drain()?,
            rows: Vec::new().into_iter(),
            schema,
            source_width,
            key_count,
        })
    }

    fn next_record(&mut self) -> ExecResult<Option<DecoratedRow>> {
        loop {
            if let Some(row) = self.rows.next() {
                return decode_record(&self.schema, row, self.source_width, self.key_count)
                    .map(Some);
            }
            let Some(batch) = self.batches.next().transpose()? else {
                return Ok(None);
            };
            validate_run_batch(&batch, &self.schema)?;
            self.rows = batch.rows.into_iter();
        }
    }
}

struct HeapItem {
    record: DecoratedRow,
    cursor: usize,
}

fn merge_group(
    runs: Vec<SortedRun>,
    keys: &SortComparison<'_>,
    keep: Option<usize>,
    mut output: SpillBuffer,
    run_schema: &RowSchema,
    source_width: usize,
) -> ExecResult<SortedRun> {
    debug_assert!(!runs.is_empty());
    debug_assert!(runs.len() <= EXTERNAL_SORT_MERGE_FAN_IN);
    let mut cursors = Vec::with_capacity(runs.len());
    let mut heap = Vec::with_capacity(runs.len());
    let compare = |left: &HeapItem, right: &HeapItem| {
        compare_records(keys, source_width, &left.record, &right.record)
    };

    for run in runs {
        cursors.push(MergeCursor::new(
            run.buffer,
            run_schema.clone(),
            source_width,
            keys.keys.len(),
        )?);
        let cursor = cursors.len() - 1;
        if let Some(record) = cursors[cursor].next_record()? {
            crate::spill::merge_heap::push(&mut heap, HeapItem { record, cursor }, compare)?;
        }
    }

    let mut writer = SpillBatchWriter::new(run_schema.clone())?;
    let mut emitted = 0_usize;
    while !heap.is_empty() && keep.is_none_or(|keep| emitted < keep) {
        let item = crate::spill::merge_heap::pop(&mut heap, compare)?
            .ok_or_else(|| ExecError::Other("external sort merge heap became empty".into()))?;
        let cursor = item.cursor;
        writer.push(&mut output, item.record.row)?;
        emitted = emitted
            .checked_add(1)
            .ok_or_else(|| ExecError::Other("external sort emitted-row count overflow".into()))?;
        if let Some(record) = cursors[cursor].next_record()? {
            crate::spill::merge_heap::push(&mut heap, HeapItem { record, cursor }, compare)?;
        }
    }
    writer.finish(&mut output)?;
    output.spill_pending()?;
    Ok(SortedRun { buffer: output })
}

#[cfg(test)]
mod tests {
    mod files;
    mod physical_keys;

    mod enums;
    mod legacy_vectors;
    mod top_k;
    use crate::RowSchemaExecution;
    use std::collections::BTreeMap;
    use std::io::Write as _;
    use std::sync::Arc;

    use super::*;
    use crate::physical::{run_to_batches, run_to_rows};
    use crate::scalar::ScalarExpr;
    use crate::scan::TableScan;
    use uqa_sql::expr::RowLookup as _;
    use uqa_sql::ResultRow;

    struct Columns;

    struct PhysicalRowsScan {
        schema: RowSchema,
        rows: Option<Vec<PhysicalRow>>,
    }

    impl PhysicalOperator for PhysicalRowsScan {
        fn row_schema(&self) -> &RowSchema {
            &self.schema
        }

        fn open(&mut self) -> ExecResult<()> {
            Ok(())
        }

        fn next(&mut self) -> ExecResult<Option<Batch>> {
            Ok(self
                .rows
                .take()
                .map(|rows| Batch::from_physical_rows(self.schema.clone(), rows)))
        }

        fn close(&mut self) -> ExecResult<()> {
            Ok(())
        }
    }

    impl crate::relational::ExpressionEvaluator for Columns {
        fn evaluate(
            &self,
            expression: &ScalarExpr,
            row: &dyn uqa_sql::expr::RowLookup,
        ) -> ExecResult<Value> {
            match expression {
                ScalarExpr::Column(name) => Ok(row.column(name).cloned().unwrap_or(Value::Null)),
                _ => Err(ExecError::Other(
                    "test evaluator only supports columns".into(),
                )),
            }
        }
    }

    fn row(key: i64, input: i64) -> ResultRow {
        BTreeMap::from([
            ("key".into(), Value::Int(key)),
            ("input".into(), Value::Int(input)),
        ])
    }

    fn sort(rows: Vec<ResultRow>, budget: usize, keep: Option<usize>) -> ExternalSort<'static> {
        sort_by(rows, budget, keep, false, None)
    }

    fn sort_by(
        rows: Vec<ResultRow>,
        budget: usize,
        keep: Option<usize>,
        descending: bool,
        nulls_first: Option<bool>,
    ) -> ExternalSort<'static> {
        ExternalSort::new(
            Box::new(TableScan::from_rows(
                vec!["key".into(), "input".into()],
                rows,
            )),
            vec![SortKey {
                expr: ScalarExpr::Column("key".into()),
                descending,
                nulls_first,
            }],
            Arc::new(Columns),
            keep,
            budget,
        )
    }

    fn int_column(rows: &[ResultRow], column: &str) -> Vec<i64> {
        rows.iter()
            .map(|row| match row.get(column) {
                Some(Value::Int(value)) => *value,
                value => panic!("unexpected {column} value: {value:?}"),
            })
            .collect()
    }

    #[test]
    fn tiny_budget_builds_many_runs_and_multi_pass_merge() {
        let rows = (0..(EXTERNAL_SORT_MERGE_FAN_IN as i64 * 2 + 5))
            .rev()
            .map(|value| row(value, value))
            .collect();
        let mut operator = sort(rows, 1, None);
        let observation = crate::query::measurement::ScanObservation::new(
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )
        .unwrap();
        operator.observe_method(Some(&observation));
        assert_eq!(observation.method(), None);
        operator.open().unwrap();
        assert_eq!(
            observation.method(),
            Some(uqa_sql::result::explain::SortMethod::ExternalMerge)
        );
        assert!(operator.initial_run_count() > EXTERNAL_SORT_MERGE_FAN_IN);
        assert!(operator.merge_pass_count() >= 2);
        let mut output = Vec::new();
        while let Some(batch) = operator.next().unwrap() {
            output.extend(batch.into_result_rows());
        }
        operator.close().unwrap();
        assert_eq!(
            int_column(&output, "key"),
            (0..(EXTERNAL_SORT_MERGE_FAN_IN as i64 * 2 + 5)).collect::<Vec<_>>()
        );
    }

    #[test]
    fn equal_keys_keep_original_input_order_across_runs() {
        let rows = (0..40).map(|input| row(7, input)).collect();
        let mut operator = sort(rows, 1, None);
        let (_, output) = run_to_rows(&mut operator).unwrap();
        assert_eq!(int_column(&output, "input"), (0..40).collect::<Vec<_>>());
    }

    #[test]
    fn keep_is_global_top_k_across_multiple_runs() {
        let rows = (0..100).rev().map(|value| row(value, value)).collect();
        let mut operator = sort(rows, 1, Some(7));
        let (_, output) = run_to_rows(&mut operator).unwrap();
        assert_eq!(int_column(&output, "key"), (0..7).collect::<Vec<_>>());
    }

    #[test]
    fn spill_creation_error_is_propagated() {
        let not_a_directory = tempfile::NamedTempFile::new().unwrap();
        let mut operator = sort(vec![row(1, 0)], 0, None)
            .with_spill_directory(not_a_directory.path().to_path_buf());
        let error = operator.open().unwrap_err();
        assert!(error.to_string().contains("failed to create spill file"));
    }

    #[test]
    fn large_budget_single_run_does_not_create_a_spill_file() {
        let not_a_directory = tempfile::NamedTempFile::new().unwrap();
        let rows = (0..20).rev().map(|value| row(value, value)).collect();
        let mut operator =
            sort(rows, 1_000_000, None).with_spill_directory(not_a_directory.path().to_path_buf());
        let (_, output) = run_to_rows(&mut operator).unwrap();
        assert_eq!(int_column(&output, "key"), (0..20).collect::<Vec<_>>());
        assert_eq!(operator.initial_run_count(), 1);
        assert_eq!(operator.merge_pass_count(), 0);
    }

    #[test]
    fn spill_batch_schema_overhead_is_amortized_across_sort_rows() {
        let rows = (0..20_000).rev().map(|value| row(value, value)).collect();
        let mut operator = sort(rows, 4 * 1024 * 1024, None);

        operator.open().unwrap();
        assert_eq!(operator.initial_run_count(), 1);
        assert_eq!(operator.merge_pass_count(), 0);
        operator.close().unwrap();
    }

    #[test]
    fn mixed_lock_origins_add_metadata_for_origin_free_rows_to_the_batch_budget() {
        let schema = RowSchema::new(vec!["value".into()]);
        let plain = PhysicalRow::from_values(vec![Value::Int(1)]);
        let locked = PhysicalRow::from_values(vec![Value::Int(2)])
            .with_lock_origin(crate::RowLockOrigin::new("source", "public.source", 2));
        let overhead = EncodedBatchSizer::new(&schema).unwrap().bytes();
        let mut plain_size = EncodedBatchSizer::new(&schema).unwrap();
        plain_size.append(&plain).unwrap();
        let plain_record_bytes = plain_size.bytes() - overhead;
        let mut locked_size = EncodedBatchSizer::new(&schema).unwrap();
        locked_size.append(&locked).unwrap();
        let locked_record_bytes = locked_size.bytes() - overhead;
        let mut size = EncodedBatchSizer::new(&schema).unwrap();
        size.append(&plain).unwrap();
        let without_retroactive_metadata = overhead + plain_record_bytes + locked_record_bytes;
        size.append(&locked).unwrap();
        let batch = Batch::from_physical_rows(schema, vec![plain, locked]);

        assert_eq!(size.bytes(), SpillBuffer::encoded_size(&batch).unwrap());
        assert_eq!(size.bytes(), without_retroactive_metadata + 8);
    }

    #[test]
    fn corrupt_run_read_error_is_propagated() {
        let keys = vec![SortKey {
            expr: ScalarExpr::Column("key".into()),
            descending: false,
            nulls_first: None,
        }];
        let schema = run_schema(2, 1);
        let record = PhysicalRow::from_values(vec![
            Value::Int(1),
            Value::Int(0),
            Value::Int(1),
            Value::Bytes(0_u64.to_be_bytes().to_vec()),
        ]);
        let mut buffer = SpillBuffer::new(0);
        buffer
            .push(Batch::from_physical_rows(schema.clone(), vec![record]))
            .unwrap();
        let path = buffer.spill_path().unwrap().to_path_buf();
        let mut corrupt = std::fs::OpenOptions::new().append(true).open(path).unwrap();
        corrupt.write_all(&1_u64.to_le_bytes()).unwrap();
        corrupt.write_all(&[0xff]).unwrap();
        corrupt.flush().unwrap();

        let result = merge_group(
            vec![SortedRun { buffer }],
            &SortComparison {
                keys: &keys,
                types: &[],
                control: uqa_core::memory::ProductionControl::uncontrolled(),
                enums: None,
                states: &[],
                domain: SortComparisonDomain::SQLOrdering,
                cancellation: None,
            },
            None,
            SpillBuffer::new(0),
            &schema,
            2,
        );
        let error = match result {
            Ok(_) => panic!("corrupt run unexpectedly merged"),
            Err(error) => error,
        };
        assert!(error
            .to_string()
            .contains("invalid authenticated temporary file length"));
    }

    #[test]
    fn corrupt_run_key_width_is_reported_before_comparison() {
        let schema = run_schema(2, 0);
        let record = PhysicalRow::from_values(vec![
            Value::Int(1),
            Value::Int(0),
            Value::Bytes(0_u64.to_be_bytes().to_vec()),
        ]);
        let error = match decode_record(&schema, record, 2, 1) {
            Ok(_) => panic!("corrupt run record unexpectedly decoded"),
            Err(error) => error,
        };
        assert!(error
            .to_string()
            .contains("invalid external sort run key count"));
    }

    #[test]
    fn collated_column_keeps_its_order_across_runs_and_top_k() {
        let turkish = uqa_sql::catalog::collations::system_collation_named("tr-x-icu")
            .unwrap()
            .oid;
        let schema = RowSchema::with_types(
            vec!["key".into(), "input".into()],
            vec![
                Some(uqa_sql::ColumnType::Text),
                Some(uqa_sql::ColumnType::BigInteger),
            ],
        )
        .with_column_collations([Some(turkish), None]);
        for budget in [1, 1_000_000] {
            for keep in [None, Some(3)] {
                let rows = (0..40)
                    .map(|id| {
                        PhysicalRow::from_values(vec![
                            Value::Str(if id % 2 == 0 { "Z" } else { "Ö" }.into()),
                            Value::Int(id),
                        ])
                    })
                    .collect();
                let scan = PhysicalRowsScan {
                    schema: schema.clone(),
                    rows: Some(rows),
                };
                let mut operator = ExternalSort::new(
                    Box::new(scan),
                    vec![SortKey {
                        expr: ScalarExpr::Column("key".into()),
                        descending: false,
                        nulls_first: None,
                    }],
                    Arc::new(Columns),
                    keep,
                    budget,
                );
                let (_, rows) = run_to_rows(&mut operator).unwrap();
                let expected: Vec<_> = (1..40)
                    .step_by(2)
                    .chain((0..40).step_by(2))
                    .take(keep.unwrap_or(40))
                    .collect();
                assert_eq!(int_column(&rows, "input"), expected);
                if budget == 1 {
                    assert!(operator.initial_run_count() > EXTERNAL_SORT_MERGE_FAN_IN);
                    assert!(operator.merge_pass_count() > 1);
                } else {
                    assert_eq!(operator.initial_run_count(), 1);
                }
            }
        }
    }

    #[test]
    fn forced_spill_preserves_hidden_alias_and_public_column_slots() {
        let base = RowSchema::new(vec!["value".into(), "key".into()]);
        let aliased = RowSchema::with_identity_aliases(
            &base,
            &[(crate::ColumnIdentity::qualified("source", "value"), 0)],
        );
        let schema = RowSchema::append(&aliased, &["value".into()]);
        let rows = vec![
            PhysicalRow::from_values(vec![Value::Str("source-b".into()), Value::Int(2)])
                .append_values(vec![Value::Str("projected-b".into())]),
            PhysicalRow::from_values(vec![Value::Str("source-a".into()), Value::Int(1)])
                .append_values(vec![Value::Str("projected-a".into())]),
        ];
        let scan = PhysicalRowsScan {
            schema,
            rows: Some(rows),
        };
        let mut operator = ExternalSort::new(
            Box::new(scan),
            vec![SortKey {
                expr: ScalarExpr::Column("key".into()),
                descending: false,
                nulls_first: None,
            }],
            Arc::new(Columns),
            None,
            1,
        );

        let batches = run_to_batches(&mut operator).unwrap();
        assert!(operator.initial_run_count() > 1);
        let values = batches
            .iter()
            .flat_map(|batch| {
                batch.rows.iter().map(|row| {
                    let view = batch.schema.view(row);
                    (
                        view.get("value").cloned(),
                        view.qualified_column("source", "value").cloned(),
                    )
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(
            values,
            vec![
                (
                    Some(Value::Str("projected-a".into())),
                    Some(Value::Str("source-a".into()))
                ),
                (
                    Some(Value::Str("projected-b".into())),
                    Some(Value::Str("source-b".into()))
                ),
            ]
        );
    }

    #[test]
    fn forced_spill_preserves_duplicate_logical_columns_positionally() {
        let schema = RowSchema::new(vec!["value".into(), "value".into(), "key".into()]);
        let scan = PhysicalRowsScan {
            schema,
            rows: Some(vec![
                PhysicalRow::from_values(vec![
                    Value::Str("left-b".into()),
                    Value::Str("right-b".into()),
                    Value::Int(2),
                ]),
                PhysicalRow::from_values(vec![
                    Value::Str("left-a".into()),
                    Value::Str("right-a".into()),
                    Value::Int(1),
                ]),
            ]),
        };
        let mut operator = ExternalSort::new(
            Box::new(scan),
            vec![SortKey {
                expr: ScalarExpr::Column("key".into()),
                descending: false,
                nulls_first: None,
            }],
            Arc::new(Columns),
            None,
            1,
        );

        let batches = run_to_batches(&mut operator).unwrap();
        assert!(operator.initial_run_count() > 1);
        assert_eq!(operator.schema(), ["value", "value", "key"]);
        let values = batches
            .iter()
            .flat_map(|batch| {
                batch.rows.iter().map(|row| {
                    let view = batch.schema.view(row);
                    (view.value_at(0).cloned(), view.value_at(1).cloned())
                })
            })
            .collect::<Vec<_>>();
        assert_eq!(
            values,
            vec![
                (
                    Some(Value::Str("left-a".into())),
                    Some(Value::Str("right-a".into()))
                ),
                (
                    Some(Value::Str("left-b".into())),
                    Some(Value::Str("right-b".into()))
                ),
            ]
        );
    }

    #[test]
    fn empty_input_and_zero_keep_are_empty() {
        let mut empty = sort(Vec::new(), 1, None);
        assert_eq!(run_to_rows(&mut empty).unwrap().1.len(), 0);

        let rows = (0..10).map(|value| row(value, value)).collect();
        let mut zero = sort(rows, 1, Some(0));
        assert_eq!(run_to_rows(&mut zero).unwrap().1.len(), 0);
    }
}
