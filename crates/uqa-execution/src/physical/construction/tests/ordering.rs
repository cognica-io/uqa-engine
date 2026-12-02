//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{closed, input, Input};
use crate::relational::{DefaultExpressionEvaluator, SortKeyRef};
use crate::{ExternalSort, Limit, ScalarExpr};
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
