//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{resolved_order_keys, ProductionControl, SortKeyRef};
use crate::{relational::DefaultExpressionEvaluator, ScalarExpr};
use uqa_core::{memory::MemoryBudget, CancellationToken, Value};

#[test]
fn repeated_ordering_terms_borrow_the_first_expression_and_keep_its_direction() {
    let expression = ScalarExpr::Literal(Value::Str("s".repeat(2 << 20)));
    let ascending = SortKeyRef {
        expr: &expression,
        descending: false,
        nulls_first: None,
    };
    let descending = SortKeyRef {
        descending: true,
        nulls_first: Some(true),
        ..ascending
    };
    let memory = MemoryBudget::new(4096);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&memory, &original, &invoking);
    let evaluator = DefaultExpressionEvaluator::shared(Vec::new());
    let mut keys = None;
    let allocation = allocation_counter::measure(|| {
        keys = Some(
            resolved_order_keys(
                [ascending, descending],
                &[],
                None,
                evaluator.as_ref(),
                &control,
            )
            .unwrap(),
        );
    });
    let keys = keys.unwrap();
    assert!(allocation.bytes_total < 32 << 10, "{allocation:?}");
    assert_eq!(keys.len(), 1);
    assert!(std::ptr::eq(keys[0].expr, &raw const expression));
    assert!(!keys[0].descending);
    assert_eq!(keys[0].nulls_first, None);
    assert!(memory.used() > 0);
    drop(keys);
    assert_eq!(memory.used(), 0);
}
