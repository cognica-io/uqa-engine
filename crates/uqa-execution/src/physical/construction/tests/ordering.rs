//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{closed, input, Input};
use crate::relational::{DefaultExpressionEvaluator, SortKeyRef};
use crate::{ColumnSelection, ExternalSort, Limit, PhysicalOperator, ScalarExpr};
use uqa_core::{
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};
use uqa_sql::SQLError;

#[derive(Clone, Copy, Debug)]
enum Slice {
    Limit,
    Ties,
    Sort,
    TopK,
}

impl Slice {
    fn build(
        self,
        child: Input<'static>,
        control: &ProductionControl<'_>,
    ) -> Result<Input<'static>, SQLError> {
        let expression = ScalarExpr::Column("n0".into());
        let keys = [SortKeyRef {
            expr: &expression,
            descending: true,
            nulls_first: Some(false),
        }];
        let evaluator = DefaultExpressionEvaluator::shared(Vec::new());
        Ok(match self {
            Self::Limit => Limit::new_with_control(child, 0, Some(3), control)?,
            Self::Ties => Limit::with_ties_and_control(child, 0, 3, &keys, evaluator, control)?,
            Self::Sort | Self::TopK => ExternalSort::new_with_control(
                child,
                keys,
                evaluator,
                matches!(self, Self::TopK).then_some(3),
                8192,
                crate::relational::SortComparisonDomain::SqlOrdering,
                control,
            )?,
        })
    }
}

#[test]
fn ordered_constructors_retain_their_layout_and_close_a_rejected_input() {
    for kind in [Slice::Limit, Slice::Ties, Slice::Sort, Slice::TopK] {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let high = MemoryBudget::new(1024 * 1024);
        let (child, counts) = input(3, "ordering input close failed");
        let mut built = kind
            .build(child, &ProductionControl::new(&high, &original, &invoking))
            .unwrap();
        assert!(
            high.used() >= size_of::<Limit<'_>>().min(size_of::<ExternalSort<'_>>()),
            "{kind:?}"
        );
        let required = high.peak();
        let _ = built.close();
        drop(built);
        closed(&counts);
        assert_eq!(high.used(), 0, "{kind:?}");
        for limit in [0, required - 1] {
            let low = MemoryBudget::new(limit);
            let (child, counts) = input(3, "ordering input close failed");
            let error = kind
                .build(child, &ProductionControl::new(&low, &original, &invoking))
                .err()
                .expect("unadmitted ordering constructor");
            assert_eq!(error.sqlstate(), Some("53200"), "{kind:?}: {error}");
            assert!(error
                .detail()
                .unwrap()
                .contains("ordering input close failed"));
            closed(&counts);
            assert_eq!(low.used(), 0, "{kind:?}");
        }
    }
}

#[test]
fn physical_order_output_admits_aliases_and_closes_the_input_on_failure() {
    let alias = "x".repeat(4 << 20);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let memory = MemoryBudget::new(64 << 20);
    let control = ProductionControl::new(&memory, &original, &invoking);
    let build = |child| {
        ColumnSelection::with_physical_output(
            child,
            [(alias.as_str(), 1), ("first", 0)].into_iter(),
            &control,
        )
    };
    let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
    let (child, counts) = input(2, "ordering output close failed");
    let mut rejected = None;
    let allocations = allocation_counter::measure(|| rejected = Some(build(child)));
    let error = rejected.unwrap().err().expect("oversized output alias");
    assert_eq!(error.sqlstate(), Some("53200"));
    assert!(error
        .detail()
        .unwrap()
        .contains("ordering output close failed"));
    assert!(allocations.bytes_total < 256 << 10, "{allocations:?}");
    closed(&counts);
    assert_eq!(memory.used(), occupied.bytes());
    drop(occupied);

    let (child, counts) = input(2, "ordering output close failed");
    let mut selected = build(child).unwrap();
    let reader = selected.row_schema().clone();
    assert_eq!(reader.exact_slot(&alias), Some(1));
    assert_eq!(reader.exact_slot("first"), Some(0));
    assert!(selected.close().is_err());
    drop(selected);
    closed(&counts);
    assert!(memory.used() >= alias.len());
    drop(reader);
    assert_eq!(memory.used(), 0);
}

#[test]
fn set_operation_inputs_share_the_admitted_output_declaration() {
    use super::input_with_schema;
    use crate::{ExternalSetOperation, RowSchema};
    use uqa_sql::{ast::SetOpKind, ColumnType};

    let name = "x".repeat(4 << 20);
    let schema = RowSchema::with_types(vec![name.clone()], vec![Some(ColumnType::Integer)]);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let memory = MemoryBudget::new(128 << 20);
    let control = ProductionControl::new(&memory, &original, &invoking);
    for (kind, all) in [(SetOpKind::Union, true), (SetOpKind::Intersect, false)] {
        let build = |left, right| {
            ExternalSetOperation::new_with_sort_control(
                left,
                right,
                (kind, all),
                None,
                8192,
                DefaultExpressionEvaluator::shared(Vec::new()),
                &control,
            )
        };
        let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
        let (left, left_counts) = input_with_schema(schema.clone(), "close left set input");
        let (right, right_counts) = input_with_schema(schema.clone(), "close right set input");
        let mut result = None;
        let allocations = allocation_counter::measure(|| result = Some(build(left, right)));
        let error = crate::physical::physical_exec_error(result.unwrap().err().unwrap());
        assert_eq!(error.sqlstate(), Some("53200"));
        assert!(allocations.bytes_total < 256 << 10, "{allocations:?}");
        closed(&left_counts);
        closed(&right_counts);
        assert_eq!(memory.used(), occupied.bytes());
        drop(occupied);

        let (left, left_counts) = input_with_schema(schema.clone(), "close left set input");
        let (right, right_counts) = input_with_schema(schema.clone(), "close right set input");
        let mut operation = build(left, right).unwrap();
        let reader = operation.row_schema().clone();
        assert_eq!(reader.exact_slot(&name), Some(0));
        assert_eq!(reader.column_type(0), Some(&ColumnType::Integer));
        assert!(operation.close().is_err());
        drop(operation);
        closed(&left_counts);
        closed(&right_counts);
        assert!(memory.used() >= name.len());
        drop(reader);
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn ordered_constructors_observe_both_cancellation_owners() {
    for kind in [Slice::Limit, Slice::Ties, Slice::Sort, Slice::TopK] {
        for cancel_original in [true, false] {
            let memory = MemoryBudget::new(1024 * 1024);
            let original = CancellationToken::new();
            let invoking = CancellationToken::new();
            if cancel_original {
                original.cancel();
            } else {
                invoking.cancel();
            }
            let (child, counts) = input(3, "ordering input close failed");
            let error = kind
                .build(
                    child,
                    &ProductionControl::new(&memory, &original, &invoking),
                )
                .err()
                .expect("cancelled ordering constructor");
            assert_eq!(error.sqlstate(), Some("57014"), "{kind:?}: {error}");
            assert!(error
                .detail()
                .unwrap()
                .contains("ordering input close failed"));
            closed(&counts);
            assert_eq!(memory.used(), 0);
        }
    }
}

#[test]
fn sort_releases_partial_keys_and_closes_the_input_on_unwind() {
    let memory = MemoryBudget::new(1 << 20);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&memory, &original, &invoking);
    let expression = ScalarExpr::Column("n0".into());
    let (child, counts) = input(1, "unwind closes sort input");
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        let keys = (0..2).map(|index| {
            if index == 1 {
                assert!(memory.used() > 0);
                panic!("stop after retaining the first sort key");
            }
            SortKeyRef {
                expr: &expression,
                descending: false,
                nulls_first: None,
            }
        });
        ExternalSort::new_with_control(
            child,
            keys,
            DefaultExpressionEvaluator::shared(Vec::new()),
            None,
            8192,
            crate::relational::SortComparisonDomain::SqlOrdering,
            &control,
        )
    }));
    assert_eq!(
        result
            .err()
            .and_then(|panic| panic.downcast::<&str>().ok())
            .as_deref(),
        Some(&"stop after retaining the first sort key"),
    );
    closed(&counts);
    assert_eq!(memory.used(), 0);
}

#[test]
fn ordered_distinct_releases_both_sorts_when_the_stable_sort_cannot_be_built() {
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let build = |child, memory: &MemoryBudget| {
        let control = ProductionControl::new(memory, &original, &invoking);
        let empty_keys = control
            .finish(Vec::new(), control.empty_reservation())
            .unwrap();
        let empty_types = control
            .finish(Vec::new(), control.empty_reservation())
            .unwrap();
        crate::distinct::ordered::with_control(
            child,
            empty_keys,
            empty_types,
            DefaultExpressionEvaluator::shared(Vec::new()),
            64,
            &control,
        )
    };
    let high = MemoryBudget::new(1 << 20);
    let (child, counts) = input(4, "ordered DISTINCT close");
    let mut built = build(child, &high).unwrap();
    let required = high.peak();
    assert!(high.used() > 0);
    assert!(built.close().is_err());
    drop(built);
    closed(&counts);
    assert_eq!(high.used(), 0);

    let low = MemoryBudget::new(required - 1);
    let (child, counts) = input(4, "ordered DISTINCT close");
    let error = build(child, &low).err().expect("final sort admission");
    assert_eq!(error.sqlstate(), Some("53200"));
    assert!(error.detail().unwrap().contains("ordered DISTINCT close"));
    closed(&counts);
    assert_eq!(low.used(), 0);
}

#[test]
fn nested_set_projection_closes_its_child_and_releases_partial_levels() {
    use crate::query::relational::values::test_support::Services;
    use crate::query::set_projection::{build_set_projection_with_control, SetProjectionOutput};
    use std::sync::Arc;
    use uqa_sql::plan::{RelationalPlan, UnifiedPlan};

    let sql = "SELECT generate_series(1, generate_series(1, 2)) AS sample";
    let UnifiedPlan::Query(plan) = UnifiedPlan::lower(uqa_sql::compile(sql).unwrap().remove(0))
    else {
        panic!("expected query");
    };
    let RelationalPlan::QueryBlock(block) = plan.root else {
        panic!("expected SELECT");
    };
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let build = |child, memory: &MemoryBudget| {
        let control = ProductionControl::new(memory, &original, &invoking);
        build_set_projection_with_control(
            child,
            &Services,
            Arc::new(Services),
            &[],
            DefaultExpressionEvaluator::shared(Vec::new()),
            (8192, &control),
            SetProjectionOutput {
                projections: [("sample".into(), block.projections[0].expr.clone())],
                pass_through: false,
                batch_size: 32,
            },
        )
    };
    let high = MemoryBudget::new(1 << 20);
    let (child, counts) = input(1, "set input close failed");
    let mut built = build(child, &high).unwrap();
    let peak = high.peak();
    assert!(high.used() > 0);
    assert!(built.close().is_err());
    drop(built);
    closed(&counts);
    assert_eq!(high.used(), 0);

    let rejected = |memory: &MemoryBudget, state| {
        let (child, counts) = input(1, "set input close failed");
        let error = build(child, memory).err().expect("set construction failed");
        assert_eq!(error.sqlstate(), Some(state));
        assert_eq!(
            error
                .detail()
                .unwrap()
                .matches("set input close failed")
                .count(),
            1
        );
        closed(&counts);
        assert_eq!(memory.used(), 0);
    };
    for limit in [0, peak / 2, peak - 1] {
        rejected(&MemoryBudget::new(limit), "53200");
    }
    for token in [&original, &invoking] {
        token.cancel();
        rejected(&high, "57014");
        token.reset();
    }
}

#[test]
fn set_projection_charges_its_box_independently_of_its_shared_output_schema() {
    use crate::query::relational::values::test_support::Services;
    use crate::query::set_projection::{build_set_projection_with_control, SetProjectionOutput};
    use std::sync::Arc;

    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&memory, &token, &token);
    for pass_through in [false, true] {
        let (child, counts) = input(0, "project input closed");
        let mut operator = build_set_projection_with_control(
            child,
            &Services,
            Arc::new(Services),
            &[],
            DefaultExpressionEvaluator::shared(Vec::new()),
            (8192, &control),
            SetProjectionOutput {
                projections: [],
                pass_through,
                batch_size: 1,
            },
        )
        .unwrap();
        let output = operator.row_schema().clone();
        let header = size_of_val(operator.as_ref());
        let retained = memory.used();
        assert!(operator.close().is_err());
        drop(operator);
        closed(&counts);
        assert_eq!(retained - memory.used(), header);
        drop(output);
        assert_eq!(memory.used(), 0);
    }
}

#[test]
fn projection_box_admission_preserves_the_input_close_error_and_exact_limit() {
    let memory = MemoryBudget::new(1 << 20);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&memory, &original, &invoking);
    let header = size_of::<crate::Project<'_>>();
    let build = || {
        let (child, counts) = input(0, "project input close failed");
        let project = crate::Project::with_owned_target_evaluator(
            child,
            std::iter::empty(),
            DefaultExpressionEvaluator::shared(Vec::new()),
            &control,
        )
        .unwrap();
        (project, counts)
    };
    for token in [None, Some(&original), Some(&invoking)] {
        let (project, counts) = build();
        let available = if token.is_some() { header } else { header - 1 };
        let occupied = memory.reserve(memory.available() - available).unwrap();
        if let Some(token) = token {
            token.cancel();
        }
        let error = project.into_boxed(&control).err().unwrap();
        let state = if token.is_some() { "57014" } else { "53200" };
        assert_eq!(error.sqlstate(), Some(state));
        assert!(error
            .detail()
            .unwrap()
            .contains("project input close failed"));
        closed(&counts);
        assert_eq!(memory.used(), occupied.bytes());
        drop(occupied);
        if let Some(token) = token {
            token.reset();
        }
    }
    let (project, counts) = build();
    let occupied = memory.reserve(memory.available() - header).unwrap();
    let mut boxed = project.into_boxed(&control).unwrap();
    assert_eq!(memory.available(), 0);
    assert!(boxed.close().is_err());
    drop(boxed);
    closed(&counts);
    assert_eq!(memory.used(), occupied.bytes());
    drop(occupied);
    assert_eq!(memory.used(), 0);
}

#[test]
fn row_at_a_time_borrows_the_input_ordering_without_allocating() {
    use crate::query::row_at_a_time::RowAtATime;

    let (child, counts) = input(1, "ordered input close failed");
    let sorted = Slice::Sort
        .build(child, &ProductionControl::uncontrolled())
        .unwrap();
    let ordering = sorted.output_ordering();
    assert_eq!(ordering.len(), 1);
    let position = ordering[0].position;
    let address = ordering.as_ptr();
    let mut wrapper = None;
    let allocations = allocation_counter::measure(|| wrapper = Some(RowAtATime::new(sorted)));
    let mut wrapper = wrapper.unwrap();
    let borrowed = std::ptr::eq(wrapper.output_ordering().as_ptr(), address);
    assert_eq!(wrapper.output_ordering()[0].position, position);
    assert!(wrapper.close().is_err());
    drop(wrapper);
    closed(&counts);
    assert_eq!(allocations.bytes_total, 0);
    assert!(borrowed);
}

#[test]
fn row_at_a_time_admits_its_box_and_closes_a_rejected_input() {
    use crate::query::row_at_a_time::RowAtATime;

    let bytes = size_of::<RowAtATime<'_>>();
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    for token in [None, Some(&original), Some(&invoking)] {
        let memory = MemoryBudget::new(if token.is_some() { bytes } else { bytes - 1 });
        if let Some(token) = token {
            token.cancel();
        }
        let (child, counts) = input(1, "row demand close failed");
        let control = ProductionControl::new(&memory, &original, &invoking);
        let error = RowAtATime::with_control(child, &control).err().unwrap();
        let state = if token.is_some() { "57014" } else { "53200" };
        assert_eq!(error.sqlstate(), Some(state));
        assert_eq!(
            error
                .detail()
                .unwrap()
                .matches("row demand close failed")
                .count(),
            1
        );
        closed(&counts);
        assert_eq!(memory.used(), 0);
        if let Some(token) = token {
            token.reset();
        }
    }
    let memory = MemoryBudget::new(bytes);
    let control = ProductionControl::new(&memory, &original, &invoking);
    let (child, counts) = input(1, "row demand close failed");
    let mut operator = RowAtATime::with_control(child, &control).unwrap();
    assert_eq!(memory.used(), size_of_val(operator.as_ref()));
    assert!(operator.close().is_err());
    drop(operator);
    closed(&counts);
    assert_eq!(memory.used(), 0);
}
