//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stable DISTINCT for keys with fallible SQL comparison. Existing external runs bound the sort; the first row never invokes a key comparison.

use crate::physical::construction::OperatorBuild;
use crate::relational::{DefaultExpressionEvaluator, SortComparisonDomain, SortKeyType, SortTerm};
use crate::{
    Batch, ExecError, ExecResult, ExternalSort, PhysicalOperator, RowSchema, ScalarExpr,
    SharedExpressionEvaluator,
};
use uqa_core::memory::{MemoryReservation, Produced, ProductionControl, ProductionVec};
use uqa_core::Value;

#[cfg(test)]
pub(crate) fn operator<'a>(
    child: Box<dyn PhysicalOperator + 'a>,
    keys: Vec<ScalarExpr>,
    key_types: Vec<Option<uqa_sql::ColumnType>>,
    evaluator: SharedExpressionEvaluator<'a>,
    work_mem: usize,
) -> Box<dyn PhysicalOperator + 'a> {
    let control = ProductionControl::uncontrolled();
    let key_types = key_types
        .into_iter()
        .zip(&keys)
        .map(|(ty, key)| SortKeyType::bound(ty, key, child.row_schema()))
        .collect();
    with_control(
        child,
        control.finish(keys, None).unwrap(),
        control.finish(key_types, None).unwrap(),
        evaluator,
        work_mem,
        &control,
    )
    .unwrap()
}

pub(crate) fn with_control<'a>(
    child: Box<dyn PhysicalOperator + 'a>,
    keys: Produced<Vec<ScalarExpr>>,
    key_types: Produced<Vec<SortKeyType>>,
    evaluator: SharedExpressionEvaluator<'a>,
    work_mem: usize,
    control: &ProductionControl<'_>,
) -> Result<Box<dyn PhysicalOperator + 'a>, uqa_sql::SQLError> {
    let key_count = keys.len();
    let relation = uqa_sql::ast::InternalRelationId::allocate();
    let (child, (schema, slots, record_schema, keys, output_slots, memory)) =
        OperatorBuild::run(child, |child| {
            let (schema, slots) = child
                .row_schema()
                .canonical_projection_with_control(control)?;
            let ordinal_type = uqa_sql::ColumnType::Bytea;
            let columns = slots
                .iter()
                .map(|&slot| (child.row_schema().physical_type(slot), None))
                .chain(key_types.iter().map(SortKeyType::column_metadata))
                .chain(std::iter::once((Some(&ordinal_type), None)));
            let record_schema = RowSchema::with_internal_relation_metadata_with_control(
                relation, columns, control,
            )?;
            let keys = crate::scalar::PreparedExpressions::produced_scalars(keys, control)?;
            let mut output_slots = ProductionVec::new(*control);
            for slot in 0..slots.len() {
                output_slots.push_copy(slot)?;
            }
            let memory = control.reserve(
                size_of::<Decorate>() + size_of::<Adjacent>() + size_of::<OrderedDistinct>(),
            )?;
            Ok((
                schema,
                slots,
                record_schema,
                keys,
                output_slots.finish()?,
                memory,
            ))
        })?;
    let width = slots.len();
    let child = Box::new(Decorate {
        child,
        schema: record_schema,
        slots,
        keys,
        evaluator: std::sync::Arc::clone(&evaluator),
        ordinal: 0,
    });
    let keys = (width..width + key_count).map(|position| sort_key(relation.column(position)));
    let budget = (work_mem / 3).max(1);
    let sorted = ExternalSort::new_with_control(
        child,
        keys,
        std::sync::Arc::clone(&evaluator),
        None,
        budget,
        SortComparisonDomain::SQLOrdering,
        control,
    )?;
    let unique = Box::new(Adjacent {
        sorted,
        key_count,
        _memory: None,
        resources: control.capture(),
        key_types,
        evaluator,
        first_key: width,
        previous: None,
    });
    let stable = ExternalSort::new_with_control(
        unique,
        [sort_key(relation.column(width + key_count))],
        DefaultExpressionEvaluator::shared(Vec::new()),
        None,
        budget,
        SortComparisonDomain::SQLOrdering,
        control,
    )?;
    Ok(Box::new(OrderedDistinct {
        stable,
        schema,
        slots: output_slots,
        _memory: memory,
    }))
}

fn sort_key(column: uqa_sql::ast::InternalColumnRef) -> SortTerm<ScalarExpr> {
    SortTerm {
        expr: ScalarExpr::InternalColumn(column),
        descending: false,
        nulls_first: Some(true),
    }
}

struct Decorate<'a> {
    child: Box<dyn PhysicalOperator + 'a>,
    schema: RowSchema,
    slots: Produced<Vec<usize>>,
    keys: crate::scalar::PreparedExpressions<Produced<Vec<ScalarExpr>>>,
    evaluator: SharedExpressionEvaluator<'a>,
    ordinal: u64,
}

impl PhysicalOperator for Decorate<'_> {
    fn row_schema(&self) -> &RowSchema {
        &self.schema
    }
    fn open(&mut self) -> ExecResult<()> {
        self.ordinal = 0;
        self.child.open()
    }
    fn next(&mut self) -> ExecResult<Option<Batch>> {
        let Some(batch) = self.child.next()? else {
            return Ok(None);
        };
        let mut rows = Vec::with_capacity(batch.rows.len());
        for row in batch.rows {
            let mut keys = self
                .keys
                .iter()
                .map(|key| {
                    self.evaluator.evaluate_physical_with_function_states(
                        key,
                        &batch.schema,
                        &row,
                        self.keys.calls(),
                    )
                })
                .collect::<ExecResult<Vec<_>>>()?;
            keys.push(Value::Bytes(self.ordinal.to_be_bytes().to_vec()));
            self.ordinal = self
                .ordinal
                .checked_add(1)
                .ok_or_else(|| ExecError::Other("DISTINCT input sequence overflow".into()))?;
            rows.push(row.project_slots(&self.slots).append_values(keys));
        }
        Ok(Some(Batch::from_physical_rows(self.schema.clone(), rows)))
    }
    fn close(&mut self) -> ExecResult<()> {
        self.child.close()
    }
}

/// An ordered projected column is already a comparison key. Keep the
/// previous value across batches and retire it when the cursor closes.
pub(crate) fn adjacent_column<'a>(
    input: &mut OperatorBuild<'a>,
    key_types: Produced<Vec<SortKeyType>>,
    evaluator: SharedExpressionEvaluator<'a>,
    control: &ProductionControl<'_>,
) -> Result<(), uqa_sql::SQLError> {
    let slot = input.row_schema().physical_slot(0).ok_or_else(|| {
        uqa_sql::SQLError::Internal("ordered DISTINCT has no projected column".into())
    })?;
    let memory = control.reserve(size_of::<Adjacent>())?;
    input.wrap(|sorted| {
        Box::new(Adjacent {
            sorted,
            key_count: key_types.len(),
            _memory: memory,
            resources: control.capture(),
            key_types,
            evaluator,
            first_key: slot,
            previous: None,
        })
    });
    Ok(())
}

struct Adjacent<'a> {
    sorted: Box<dyn PhysicalOperator + 'a>,
    _memory: Option<MemoryReservation>,
    key_count: usize,
    resources: uqa_core::memory::OwnedProductionControl,
    key_types: Produced<Vec<SortKeyType>>,
    evaluator: SharedExpressionEvaluator<'a>,
    first_key: usize,
    previous: Option<Vec<Value>>,
}

impl PhysicalOperator for Adjacent<'_> {
    fn row_schema(&self) -> &RowSchema {
        self.sorted.row_schema()
    }
    fn open(&mut self) -> ExecResult<()> {
        self.previous = None;
        self.sorted.open()
    }
    fn next(&mut self) -> ExecResult<Option<Batch>> {
        while let Some(batch) = self.sorted.next()? {
            let mut rows = Vec::with_capacity(batch.rows.len());
            for row in batch.rows {
                let values = (self.first_key..self.first_key + self.key_count)
                    .map(|position| row.value(position).unwrap_or(&Value::Null).clone())
                    .collect::<Vec<_>>();
                if let Some(previous) = &self.previous {
                    if crate::relational::equal_bound_sort_key_values(
                        previous,
                        &values,
                        &self.key_types,
                        &self.resources.control(),
                        self.evaluator.enum_labels(),
                    )? {
                        continue;
                    }
                }
                self.previous = Some(values);
                rows.push(row.without_lock_origins());
            }
            if !rows.is_empty() {
                return Ok(Some(Batch::from_physical_rows(batch.schema, rows)));
            }
        }
        Ok(None)
    }
    fn close(&mut self) -> ExecResult<()> {
        self.previous = None;
        self.sorted.close()
    }
}

struct OrderedDistinct<'a> {
    stable: Box<ExternalSort<'a>>,
    schema: RowSchema,
    slots: Produced<Vec<usize>>,
    _memory: Option<MemoryReservation>,
}

impl PhysicalOperator for OrderedDistinct<'_> {
    fn row_schema(&self) -> &RowSchema {
        &self.schema
    }
    fn open(&mut self) -> ExecResult<()> {
        self.stable.open()
    }
    fn next(&mut self) -> ExecResult<Option<Batch>> {
        Ok(self.stable.next()?.map(|batch| {
            Batch::from_physical_rows(
                self.schema.clone(),
                batch
                    .rows
                    .into_iter()
                    .map(|row| row.project_slots(&self.slots))
                    .collect(),
            )
        }))
    }
    fn close(&mut self) -> ExecResult<()> {
        self.stable.close()
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::{PhysicalRow, TableScan};

    #[test]
    fn adjacent_projected_keys_span_input_batches() {
        let control = ProductionControl::uncontrolled();
        let schema = RowSchema::new(vec!["key".into()]);
        let key = SortKeyType::bound(None, &ScalarExpr::Position(0), &schema);
        let rows = [Some(1), Some(1), Some(3), Some(3), None, None]
            .into_iter()
            .map(|v| {
                Ok(PhysicalRow::from_values(vec![
                    v.map_or(Value::Null, Value::Int)
                ]))
            });
        let scan = crate::PhysicalRowIteratorScan::new(schema, Box::new(rows))
            .with_batch_size(std::num::NonZeroUsize::MIN);
        let mut grouped = OperatorBuild::build(Box::new(scan), |input| {
            adjacent_column(
                input,
                control.finish(vec![key], None)?,
                DefaultExpressionEvaluator::shared(Vec::new()),
                &control,
            )
        })
        .unwrap();
        let (_, output) = crate::physical::run_to_rows(grouped.as_mut()).unwrap();
        let keys: Vec<_> = output.iter().map(|row| row["key"].clone()).collect();
        assert_eq!(keys, [Value::Int(1), Value::Int(3), Value::Null]);
    }

    #[test]
    fn ordered_distinct_preserves_first_rows_and_input_order_across_spill() {
        let old = Value::Record(
            vec![(
                "a".into(),
                Value::Datum(uqa_core::DatumValue::new(
                    17,
                    0,
                    vec![13, b'h', b'e', b'l', b'l', b'o'],
                )),
            )]
            .into(),
        );
        let fresh = Value::Record(vec![("a".into(), Value::Bytes(b"hello".to_vec()))].into());
        let mut hash = crate::CanonicalRowHashSet::new();
        assert!(hash.insert_values(std::slice::from_ref(&old)).unwrap());
        assert!(!hash.insert_values(std::slice::from_ref(&fresh)).unwrap());
        assert!(hash.contains_borrowed(&[&fresh]).unwrap());
        let other = Value::Record(vec![("a".into(), Value::Bytes(b"abc".to_vec()))].into());
        for budget in [1, 1024 * 1024] {
            let scan = TableScan::from_physical_rows(
                RowSchema::new(vec!["key".into(), "id".into()]),
                vec![
                    PhysicalRow::from_values(vec![old.clone(), Value::Int(7)]),
                    PhysicalRow::from_values(vec![other.clone(), Value::Int(8)]),
                    PhysicalRow::from_values(vec![fresh.clone(), Value::Int(9)]),
                    PhysicalRow::from_values(vec![Value::Null, Value::Int(10)]),
                    PhysicalRow::from_values(vec![Value::Null, Value::Int(11)]),
                ],
            );
            let mut distinct = operator(
                Box::new(scan),
                vec![ScalarExpr::Position(0)],
                vec![None],
                DefaultExpressionEvaluator::shared(Vec::new()),
                budget,
            );
            let batches = crate::physical::run_to_batches(distinct.as_mut()).unwrap();
            let ids = batches
                .into_iter()
                .flat_map(|b| b.rows)
                .map(|row| row.value(1).unwrap().clone())
                .collect::<Vec<_>>();
            assert_eq!(ids, vec![Value::Int(7), Value::Int(8), Value::Int(10)]);
        }
    }

    #[test]
    fn ordered_distinct_reads_a_malformed_key_only_when_comparing_two_rows() {
        let bad = Value::Record(
            vec![(
                "a".into(),
                Value::Datum(uqa_core::DatumValue::new(
                    1700,
                    0,
                    vec![2, 0, 0, 0, 3, b'x'],
                )),
            )]
            .into(),
        );
        for budget in [1, 1024 * 1024] {
            for count in 0..=2 {
                let scan = TableScan::from_physical_rows(
                    RowSchema::new(vec!["key".into()]),
                    (0..count)
                        .map(|_| PhysicalRow::from_values(vec![bad.clone()]))
                        .collect(),
                );
                let mut distinct = operator(
                    Box::new(scan),
                    vec![ScalarExpr::Position(0)],
                    vec![None],
                    DefaultExpressionEvaluator::shared(Vec::new()),
                    budget,
                );
                let result = crate::physical::run_to_batches(distinct.as_mut());
                if count < 2 {
                    assert_eq!(
                        result.unwrap().iter().map(|b| b.rows.len()).sum::<usize>(),
                        count
                    );
                } else {
                    assert!(result
                        .unwrap_err()
                        .to_string()
                        .contains("compressed pglz data is corrupt"));
                }
            }
        }
    }
}
