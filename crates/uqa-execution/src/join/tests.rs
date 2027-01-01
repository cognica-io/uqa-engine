//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use uqa_core::Value;

use super::*;
use crate::physical::run_to_rows;
use crate::scan::TableScan;

mod enum_keys;
mod input_demand;
mod range_keys;
mod spill_work;

fn row(values: &[(&str, Value)]) -> ResultRow {
    values
        .iter()
        .map(|(column, value)| ((*column).to_string(), value.clone()))
        .collect()
}

fn evaluator() -> SharedExpressionEvaluator<'static> {
    Arc::new(TestEvaluator)
}

struct TestEvaluator;

impl crate::ExpressionEvaluator for TestEvaluator {
    fn evaluate(
        &self,
        expression: &ScalarExpr,
        row: &dyn uqa_sql::expr::RowLookup,
    ) -> ExecResult<Value> {
        Ok(crate::eval_scalar(
            expression,
            &crate::ScalarEvalContext::from_row_lookup(row, &[]),
        )?)
    }
}

#[test]
fn hash_outer_joins_preserve_unmatched_rows_on_either_build_side() {
    use uqa_sql::plan::JoinExecutionStrategy;
    for strategy in [
        JoinExecutionStrategy::Hash,
        JoinExecutionStrategy::HashBuildLeft,
    ] {
        for kind in [JoinKind::Left, JoinKind::Right, JoinKind::Full] {
            for bytes in [1, 64 * 1024] {
                let left = TableScan::from_rows(
                    vec!["l.id".into()],
                    vec![
                        row(&[("l.id", Value::Int(1))]),
                        row(&[("l.id", Value::Int(2))]),
                    ],
                );
                let right = TableScan::from_rows(
                    vec!["r.id".into()],
                    vec![
                        row(&[("r.id", Value::Int(2))]),
                        row(&[("r.id", Value::Int(3))]),
                    ],
                );
                let mut join = HashJoin::new_with_work_mem(
                    Box::new(left),
                    Box::new(right),
                    kind,
                    vec![ScalarExpr::Column("l.id".into())],
                    vec![ScalarExpr::Column("r.id".into())],
                    evaluator(),
                    row(&[("l.id", Value::Null)]),
                    row(&[("r.id", Value::Null)]),
                    bytes,
                )
                .with_strategy(strategy);
                assert_eq!(
                    join.builds_left_input(),
                    strategy == JoinExecutionStrategy::HashBuildLeft
                );
                assert_eq!(
                    join.left_key_positions.as_deref().map(Vec::as_slice),
                    Some([0].as_slice())
                );
                assert_eq!(
                    join.right_key_positions.as_deref().map(Vec::as_slice),
                    Some([0].as_slice())
                );
                let (_, rows) = run_to_rows(&mut join).unwrap();
                let unmatched_left = kind != JoinKind::Right;
                let unmatched_right = kind != JoinKind::Left;
                assert_eq!(
                    rows.len(),
                    1 + usize::from(unmatched_left) + usize::from(unmatched_right)
                );
                for (l, r, expected) in [
                    (Value::Int(1), Value::Null, unmatched_left),
                    (Value::Int(2), Value::Int(2), true),
                    (Value::Null, Value::Int(3), unmatched_right),
                ] {
                    assert_eq!(
                        rows.iter().any(|row| row["l.id"] == l && row["r.id"] == r),
                        expected,
                        "{kind:?}, {strategy:?}, {bytes} bytes: {rows:?}"
                    );
                }
            }
        }
    }
}

#[test]
fn nested_loop_outer_flags_preserve_matches_and_unmatched_rows() {
    for (kind, bytes) in [
        (JoinKind::Right, 1),
        (JoinKind::Right, 64 * 1024),
        (JoinKind::Full, 1),
        (JoinKind::Full, 64 * 1024),
    ] {
        let full = matches!(kind, JoinKind::Full);
        let left = TableScan::from_rows(
            vec!["l.id".into()],
            [1, 2].map(|id| row(&[("l.id", Value::Int(id))])).into(),
        );
        let right = TableScan::from_rows(
            vec!["r.id".into()],
            [2, 3].map(|id| row(&[("r.id", Value::Int(id))])).into(),
        );
        let mut join = NestedLoopJoin::new_with_work_mem(
            Box::new(left),
            Box::new(right),
            kind,
            Some(ScalarExpr::Binary {
                op: uqa_sql::ast::BinaryOp::Equal,
                lhs: Box::new(ScalarExpr::Column("l.id".into())),
                rhs: Box::new(ScalarExpr::Column("r.id".into())),
            }),
            evaluator(),
            row(&[("l.id", Value::Null)]),
            row(&[("r.id", Value::Null)]),
            bytes,
        );
        let (_, actual) = run_to_rows(&mut join).unwrap();
        let mut expected = vec![
            row(&[("l.id", Value::Int(2)), ("r.id", Value::Int(2))]),
            row(&[("l.id", Value::Null), ("r.id", Value::Int(3))]),
        ];
        if full {
            expected.push(row(&[("l.id", Value::Int(1)), ("r.id", Value::Null)]));
        }
        assert_eq!(actual.len(), expected.len());
        for row in expected {
            assert!(actual.contains(&row), "{actual:?}");
        }
    }
}

#[test]
fn hash_join_applies_residual_predicate_before_marking_matches() {
    let left = TableScan::from_rows(
        vec!["l.k".into(), "l.v".into()],
        vec![
            row(&[("l.k", Value::Int(1)), ("l.v", Value::Int(1))]),
            row(&[("l.k", Value::Int(1)), ("l.v", Value::Int(3))]),
        ],
    );
    let right = TableScan::from_rows(
        vec!["r.k".into(), "r.v".into()],
        vec![row(&[("r.k", Value::Int(1)), ("r.v", Value::Int(2))])],
    );
    let predicate = ScalarExpr::Binary {
        op: uqa_sql::ast::BinaryOp::Greater,
        lhs: Box::new(ScalarExpr::Column("l.v".into())),
        rhs: Box::new(ScalarExpr::Column("r.v".into())),
    };
    let mut join = HashJoin::new_with_work_mem_and_predicate(
        Box::new(left),
        Box::new(right),
        JoinKind::Full,
        vec![ScalarExpr::Column("l.k".into())],
        vec![ScalarExpr::Column("r.k".into())],
        Some(predicate),
        evaluator(),
        row(&[("l.k", Value::Null), ("l.v", Value::Null)]),
        row(&[("r.k", Value::Null), ("r.v", Value::Null)]),
        1,
    );
    let (_, rows) = run_to_rows(&mut join).unwrap();
    assert_eq!(rows.len(), 2);
    assert!(rows.iter().any(|row| {
        row["l.v"] == Value::Int(1) && row["r.k"] == Value::Null && row["r.v"] == Value::Null
    }));
    assert!(rows
        .iter()
        .any(|row| row["l.v"] == Value::Int(3) && row["r.v"] == Value::Int(2)));
}

#[test]
fn hash_join_prepares_constant_like_residual_once() {
    struct ResidualEvaluatorMustNotRun;

    impl crate::ExpressionEvaluator for ResidualEvaluatorMustNotRun {
        fn evaluate(&self, _: &ScalarExpr, _: &dyn uqa_sql::expr::RowLookup) -> ExecResult<Value> {
            Err(ExecError::Other(
                "prepared residual fell back to the scalar evaluator".into(),
            ))
        }
    }

    let left = TableScan::from_physical_rows(
        RowSchema::with_qualified_types("c", vec!["k".into()], vec![None]),
        vec![PhysicalRow::from_values(vec![Value::Int(1)])],
    );
    let right = TableScan::from_physical_rows(
        RowSchema::with_qualified_types("o", vec!["k".into(), "comment".into()], vec![None, None]),
        vec![
            PhysicalRow::from_values(vec![Value::Int(1), Value::Str("ordinary order".into())]),
            PhysicalRow::from_values(vec![
                Value::Int(1),
                Value::Str("special pending requests".into()),
            ]),
        ],
    );
    let statement = uqa_sql::compile("SELECT o.comment NOT LIKE '%special%requests%'")
        .unwrap()
        .remove(0);
    let uqa_sql::plan::UnifiedPlan::Query(query) = uqa_sql::plan::UnifiedPlan::lower(statement)
    else {
        unreachable!()
    };
    let uqa_sql::plan::RelationalPlan::QueryBlock(mut block) = query.root else {
        unreachable!()
    };
    let predicate = block.projections.remove(0).expr;
    let mut join = HashJoin::new_with_work_mem_and_predicate(
        Box::new(left),
        Box::new(right),
        JoinKind::Inner,
        vec![ScalarExpr::qualified_column("c", "k")],
        vec![ScalarExpr::qualified_column("o", "k")],
        Some(predicate),
        Arc::new(ResidualEvaluatorMustNotRun),
        ResultRow::new(),
        ResultRow::new(),
        1024 * 1024,
    );

    let (_, rows) = run_to_rows(&mut join).unwrap();
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["comment"], Value::Str("ordinary order".into()));
}

#[test]
fn nested_loop_predicate_errors_propagate() {
    struct FailingEvaluator;
    impl crate::ExpressionEvaluator for FailingEvaluator {
        fn evaluate(&self, _: &ScalarExpr, _: &dyn uqa_sql::expr::RowLookup) -> ExecResult<Value> {
            Err(crate::ExecError::Other("join predicate failed".into()))
        }
    }
    let left = TableScan::from_rows(vec!["l".into()], vec![row(&[("l", Value::Int(1))])]);
    let right = TableScan::from_rows(vec!["r".into()], vec![row(&[("r", Value::Int(1))])]);
    let mut join = NestedLoopJoin::new(
        Box::new(left),
        Box::new(right),
        JoinKind::Inner,
        Some(ScalarExpr::Literal(Value::Bool(true))),
        Arc::new(FailingEvaluator),
        ResultRow::new(),
        ResultRow::new(),
    );
    let error = run_to_rows(&mut join).unwrap_err();
    assert!(error.to_string().contains("join predicate failed"));
}

#[test]
fn high_cardinality_hash_join_spills_output() {
    let left = TableScan::from_rows(
        vec!["l.k".into(), "l.id".into()],
        (0..48)
            .map(|id| row(&[("l.k", Value::Int(1)), ("l.id", Value::Int(id))]))
            .collect(),
    );
    let right = TableScan::from_rows(
        vec!["r.k".into(), "r.id".into()],
        (0..48)
            .map(|id| row(&[("r.k", Value::Int(1)), ("r.id", Value::Int(id))]))
            .collect(),
    );
    let mut join = HashJoin::new_with_work_mem(
        Box::new(left),
        Box::new(right),
        JoinKind::Inner,
        vec![ScalarExpr::Column("l.k".into())],
        vec![ScalarExpr::Column("r.k".into())],
        evaluator(),
        ResultRow::new(),
        ResultRow::new(),
        1,
    );
    let (_, rows) = run_to_rows(&mut join).unwrap();
    assert!(join.output_has_spilled());
    assert!(join.right_input_has_spilled());
    assert!(join.hash_index_has_spilled());
    assert_eq!(rows.len(), 48 * 48);
}

#[test]
fn hash_join_keeps_fitting_build_state_in_memory() {
    let left = TableScan::from_rows(
        vec!["l.k".into()],
        (0..32)
            .map(|key| row(&[("l.k", Value::Int(key))]))
            .collect(),
    );
    let right = TableScan::from_rows(
        vec!["r.k".into()],
        (0..32)
            .map(|key| row(&[("r.k", Value::Int(key))]))
            .collect(),
    );
    let mut join = HashJoin::new_with_work_mem(
        Box::new(left),
        Box::new(right),
        JoinKind::Inner,
        vec![ScalarExpr::Column("l.k".into())],
        vec![ScalarExpr::Column("r.k".into())],
        evaluator(),
        ResultRow::new(),
        ResultRow::new(),
        1024 * 1024,
    );
    let (_, rows) = run_to_rows(&mut join).unwrap();
    assert_eq!(rows.len(), 32);
    assert!(!join.right_input_has_spilled());
    assert!(!join.hash_index_has_spilled());
    assert!(!join.output_has_spilled());
}

#[test]
fn spilled_hash_join_preserves_a_projected_build_layout() {
    let left = TableScan::from_rows(vec!["l.k".into()], vec![row(&[("l.k", Value::Int(1))])]);
    let right = crate::Project::appending(
        Box::new(TableScan::from_rows(
            vec!["r.k".into(), "r.payload".into()],
            vec![row(&[
                ("r.k", Value::Int(1)),
                ("r.payload", Value::Str("kept".into())),
            ])],
        )),
        vec![("r.k".into(), ScalarExpr::Column("r.k".into()))],
        Vec::new(),
    );
    let mut join = HashJoin::new_with_work_mem(
        Box::new(left),
        Box::new(right),
        JoinKind::Inner,
        vec![ScalarExpr::Column("l.k".into())],
        vec![ScalarExpr::Column("r.k".into())],
        evaluator(),
        ResultRow::new(),
        ResultRow::new(),
        1,
    );

    let (_, rows) = run_to_rows(&mut join).unwrap();
    assert!(join.right_input_has_spilled());
    assert_eq!(rows.len(), 1);
    assert_eq!(rows[0]["r.k"], Value::Int(1));
    assert_eq!(rows[0]["r.payload"], Value::Str("kept".into()));
}

#[test]
fn unique_inner_hash_join_streams_probe_batches_after_open() {
    struct CountingProbe {
        schema: Vec<String>,
        next: usize,
        end: usize,
        batch_calls: Arc<AtomicUsize>,
    }

    impl crate::RowSource for CountingProbe {
        fn schema(&self) -> &[String] {
            &self.schema
        }

        fn estimated_cardinality(&self) -> Option<u64> {
            u64::try_from(self.end - self.next).ok()
        }

        fn next_row(&mut self) -> ExecResult<Option<ResultRow>> {
            panic!("TableScan must use the probe's batch implementation")
        }

        fn next_batch(&mut self, max_rows: usize) -> ExecResult<Vec<ResultRow>> {
            self.batch_calls.fetch_add(1, Ordering::Relaxed);
            let end = self.next.saturating_add(max_rows).min(self.end);
            let rows = (self.next..end)
                .map(|id| row(&[("r.k", Value::Int(1)), ("r.id", Value::Int(id as i64))]))
                .collect();
            self.next = end;
            Ok(rows)
        }
    }

    for build_left in [true, false] {
        let build = TableScan::from_rows(vec!["l.k".into()], vec![row(&[("l.k", Value::Int(1))])]);
        let batch_calls = Arc::new(AtomicUsize::new(0));
        let probe = TableScan::new(Box::new(CountingProbe {
            schema: vec!["r.k".into(), "r.id".into()],
            next: 0,
            end: crate::DEFAULT_BATCH_SIZE * 2,
            batch_calls: batch_calls.clone(),
        }));
        let (left, right, left_key, right_key): (
            Box<dyn PhysicalOperator>,
            Box<dyn PhysicalOperator>,
            &str,
            &str,
        ) = if build_left {
            (Box::new(build), Box::new(probe), "l.k", "r.k")
        } else {
            (Box::new(probe), Box::new(build), "r.k", "l.k")
        };
        let mut join = HashJoin::new(
            left,
            right,
            JoinKind::Inner,
            vec![ScalarExpr::Column(left_key.into())],
            vec![ScalarExpr::Column(right_key.into())],
            evaluator(),
            ResultRow::new(),
            ResultRow::new(),
        );

        join.build_left = build_left;
        join.open().unwrap();
        assert_eq!(batch_calls.load(Ordering::Relaxed), 0);
        assert_eq!(
            join.next().unwrap().unwrap().rows.len(),
            crate::DEFAULT_BATCH_SIZE
        );
        assert_eq!(batch_calls.load(Ordering::Relaxed), 1);
        assert_eq!(
            join.next().unwrap().unwrap().rows.len(),
            crate::DEFAULT_BATCH_SIZE
        );
        assert_eq!(batch_calls.load(Ordering::Relaxed), 2);
        assert!(join.next().unwrap().is_none());
        assert_eq!(batch_calls.load(Ordering::Relaxed), 3);
        assert!(!join.output_has_spilled());
        join.close().unwrap();
    }
}

#[test]
fn inner_hash_join_builds_the_smaller_estimated_input() {
    let left = TableScan::from_rows(
        vec!["l.k".into(), "l.value".into()],
        vec![
            row(&[("l.k", Value::Int(1)), ("l.value", Value::Int(10))]),
            row(&[("l.k", Value::Int(2)), ("l.value", Value::Int(20))]),
        ],
    );
    let right = TableScan::from_rows(
        vec!["r.k".into(), "r.value".into()],
        (0..16)
            .map(|key| row(&[("r.k", Value::Int(key)), ("r.value", Value::Int(key * 100))]))
            .collect(),
    );
    let mut join = HashJoin::new(
        Box::new(left),
        Box::new(right),
        JoinKind::Inner,
        vec![ScalarExpr::Column("l.k".into())],
        vec![ScalarExpr::Column("r.k".into())],
        evaluator(),
        ResultRow::new(),
        ResultRow::new(),
    );
    assert!(join.builds_left_input());

    let (_, rows) = run_to_rows(&mut join).unwrap();
    assert_eq!(rows.len(), 2);
    assert_eq!(rows[0]["l.value"], Value::Int(10));
    assert_eq!(rows[0]["r.value"], Value::Int(100));
}

#[test]
fn empty_smaller_inner_build_does_not_read_the_probe_input() {
    struct NeverRead {
        schema: Vec<String>,
    }

    impl crate::RowSource for NeverRead {
        fn schema(&self) -> &[String] {
            &self.schema
        }

        fn estimated_cardinality(&self) -> Option<u64> {
            Some(10)
        }

        fn next_row(&mut self) -> ExecResult<Option<ResultRow>> {
            panic!("empty inner build must short-circuit its probe input")
        }
    }

    let left = TableScan::from_rows(vec!["l.k".into()], Vec::new());
    let right = TableScan::new(Box::new(NeverRead {
        schema: vec!["r.k".into()],
    }));
    let mut join = HashJoin::new(
        Box::new(left),
        Box::new(right),
        JoinKind::Inner,
        vec![ScalarExpr::Column("l.k".into())],
        vec![ScalarExpr::Column("r.k".into())],
        evaluator(),
        ResultRow::new(),
        ResultRow::new(),
    );
    assert!(join.builds_left_input());

    let (_, rows) = run_to_rows(&mut join).unwrap();
    assert_eq!(rows.len(), 0);
}

#[test]
fn high_cardinality_nested_loop_join_spills_output() {
    let left = TableScan::from_rows(
        vec!["l.id".into()],
        (0..48).map(|id| row(&[("l.id", Value::Int(id))])).collect(),
    );
    let right = TableScan::from_rows(
        vec!["r.id".into()],
        (0..48).map(|id| row(&[("r.id", Value::Int(id))])).collect(),
    );
    let mut join = NestedLoopJoin::new_with_work_mem(
        Box::new(left),
        Box::new(right),
        JoinKind::Cross,
        None,
        evaluator(),
        ResultRow::new(),
        ResultRow::new(),
        1,
    );
    let (_, rows) = run_to_rows(&mut join).unwrap();
    assert!(join.output_has_spilled());
    assert!(join.right_input_has_spilled());
    assert_eq!(rows.len(), 48 * 48);
}

#[test]
fn nested_loop_join_keeps_fitting_build_state_in_memory() {
    let left = TableScan::from_rows(
        vec!["l.id".into()],
        (0..8).map(|id| row(&[("l.id", Value::Int(id))])).collect(),
    );
    let right = TableScan::from_rows(
        vec!["r.id".into()],
        (0..8).map(|id| row(&[("r.id", Value::Int(id))])).collect(),
    );
    let mut join = NestedLoopJoin::new_with_work_mem(
        Box::new(left),
        Box::new(right),
        JoinKind::Cross,
        None,
        evaluator(),
        ResultRow::new(),
        ResultRow::new(),
        1024 * 1024,
    );
    let (_, rows) = run_to_rows(&mut join).unwrap();
    assert_eq!(rows.len(), 8 * 8);
    assert!(!join.right_input_has_spilled());
    assert!(!join.output_has_spilled());
}

struct GeneratedRows {
    schema: Vec<String>,
    prefix: &'static str,
    next: i64,
    end: i64,
}

impl crate::RowSource for GeneratedRows {
    fn schema(&self) -> &[String] {
        &self.schema
    }

    fn next_row(&mut self) -> ExecResult<Option<ResultRow>> {
        if self.next == self.end {
            return Ok(None);
        }
        let value = self.next;
        self.next += 1;
        Ok(Some(row(&[(self.prefix, Value::Int(value))])))
    }
}

#[test]
fn tiny_work_mem_hash_join_streams_left_and_spills_distinct_build_keys() {
    const ROWS: i64 = 2_048;
    let left = TableScan::new(Box::new(GeneratedRows {
        schema: vec!["l.k".into()],
        prefix: "l.k",
        next: 0,
        end: ROWS,
    }));
    let right = TableScan::new(Box::new(GeneratedRows {
        schema: vec!["r.k".into()],
        prefix: "r.k",
        next: 0,
        end: ROWS,
    }));
    let mut join = HashJoin::new_with_work_mem(
        Box::new(left),
        Box::new(right),
        JoinKind::Inner,
        vec![ScalarExpr::Column("l.k".into())],
        vec![ScalarExpr::Column("r.k".into())],
        evaluator(),
        ResultRow::new(),
        ResultRow::new(),
        1,
    );
    let (_, rows) = run_to_rows(&mut join).unwrap();
    assert_eq!(rows.len(), ROWS as usize);
    assert!(join.right_input_has_spilled());
    assert!(join.hash_index_has_spilled());
    assert!(join.output_has_spilled());
}

struct FailingRows {
    schema: Vec<String>,
    emitted: bool,
}

impl crate::RowSource for FailingRows {
    fn schema(&self) -> &[String] {
        &self.schema
    }

    fn next_row(&mut self) -> ExecResult<Option<ResultRow>> {
        if self.emitted {
            return Err(ExecError::Other("injected join input failure".into()));
        }
        self.emitted = true;
        Ok(Some(row(&[("r.k", Value::Int(1))])))
    }
}

#[test]
fn build_side_input_error_is_propagated_before_any_join_result() {
    let left = TableScan::from_rows(vec!["l.k".into()], vec![row(&[("l.k", Value::Int(1))])]);
    let right = TableScan::new(Box::new(FailingRows {
        schema: vec!["r.k".into()],
        emitted: false,
    }));
    let mut join = HashJoin::new_with_work_mem(
        Box::new(left),
        Box::new(right),
        JoinKind::Inner,
        vec![ScalarExpr::Column("l.k".into())],
        vec![ScalarExpr::Column("r.k".into())],
        evaluator(),
        ResultRow::new(),
        ResultRow::new(),
        1,
    );
    let error = run_to_rows(&mut join).unwrap_err();
    assert!(error.to_string().contains("injected join input failure"));
}
