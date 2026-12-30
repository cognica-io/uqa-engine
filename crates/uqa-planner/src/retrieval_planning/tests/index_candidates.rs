//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{CatalogIndexRow, IndexCatalog};
use crate::retrieval_planning::indexes::index_candidates;
use std::cell::{Cell, RefCell};
use uqa_core::{Predicate, RelationIdentity, Value};
use uqa_operators::OperatorTree;
use uqa_sql::SQLError;

fn index() -> CatalogIndexRow {
    CatalogIndexRow {
        relation: RelationIdentity::new("public", "docs_id"),
        index_type: "btree".into(),
        table_name: "public.docs".into(),
        columns_json: "[\"id\"]".into(),
        parameters_json: "{}".into(),
        definition_json: None,
    }
}

fn filter(field: impl Into<String>, value: Value) -> OperatorTree {
    OperatorTree::Filter {
        field: field.into(),
        predicate: Predicate::Equals(value),
        source: None,
    }
}

#[test]
fn equality_costs_only_the_bound_key() {
    let key = Predicate::Equals(Value::Int(7));
    let probe = |field: &str, predicate: &Predicate| {
        assert_eq!(field, "id");
        assert_eq!(predicate, &key);
        Ok(Some(15))
    };
    let catalog = IndexCatalog {
        events: RefCell::default(),
        rows: vec![index()].into(),
        probe: Some(&probe),
    };
    for (unique, rows) in [(true, 1.0_f64), (false, 15.0)] {
        let estimate = crate::retrieval_planning::estimate_equality_access(
            &catalog, "docs", "id", &key, unique,
        )
        .unwrap()
        .unwrap();
        assert_eq!(estimate.output_rows.to_bits(), rows.to_bits());
        let costs = crate::CostEstimator::default();
        let expected = costs
            .estimate_unary(crate::OperatorKind::IndexScan, rows)
            .total()
            + costs
                .estimate_unary(crate::OperatorKind::Filter, rows)
                .total();
        assert_eq!(estimate.cost.to_bits(), expected.to_bits());
    }
    assert_eq!(
        *catalog.events.borrow(),
        ["row count", "cardinality", "row count"]
    );
}

#[test]
fn a_selected_index_costs_the_observed_postings_without_column_statistics() {
    for count in [0, 1, 7] {
        let probe = |_: &str, _: &Predicate| Ok(Some(count));
        let catalog = IndexCatalog {
            events: RefCell::default(),
            rows: vec![index()].into(),
            probe: Some(&probe),
        };
        let estimate = crate::retrieval_planning::estimate_operator_tree_access(
            &catalog,
            "docs",
            filter("id", Value::Int(1)),
            true,
        )
        .unwrap();
        assert_eq!(estimate.output_rows.to_bits(), (count as f64).to_bits());
        let cost = crate::CostEstimator::default()
            .estimate_unary(crate::OperatorKind::IndexScan, count as f64)
            .total();
        assert_eq!(estimate.cost.to_bits(), cost.to_bits());
        assert_eq!(
            *catalog.events.borrow(),
            [
                "has table",
                "resolve table",
                "list indexes",
                "cardinality",
                "row count",
                "table"
            ]
        );
    }
}

#[test]
fn only_filter_estimates_and_operand_order_require_column_statistics() {
    let probe = |_: &str, _: &Predicate| Ok(Some(4));
    let catalog = IndexCatalog {
        events: RefCell::default(),
        rows: vec![index()].into(),
        probe: Some(&probe),
    };
    let value = || filter("other", Value::Int(1));
    let calls = || {
        catalog
            .events
            .borrow()
            .iter()
            .filter(|event| **event == "column statistics")
            .count()
    };
    crate::retrieval_planning::optimize_operator_tree(&catalog, "docs", value()).unwrap();
    assert_eq!(calls(), 0);
    crate::retrieval_planning::estimate_operator_tree_access(&catalog, "docs", value(), true)
        .unwrap();
    assert_eq!(calls(), 1);
    let both = OperatorTree::Intersect(vec![value(), filter("id", Value::Int(2))]);
    crate::retrieval_planning::estimate_operator_tree_access(&catalog, "docs", both, true).unwrap();
    assert_eq!(calls(), 2);
    crate::retrieval_planning::query_optimizer(&catalog, "docs", &value()).unwrap();
    assert_eq!(calls(), 3);
}

#[test]
fn order_statistics_belong_to_the_intersection_that_compares_the_filter() {
    let catalog = IndexCatalog {
        events: RefCell::default(),
        rows: Vec::new().into(),
        probe: None,
    };
    let residual = || filter("kind", Value::Int(1));
    let scored = OperatorTree::Term {
        query: "needle".into(),
        field: Some("body".into()),
        scoring: None,
        top_k: None,
    };
    let compares = |tree| {
        index_candidates(&catalog, "docs", &tree, None)
            .unwrap()
            .compare_filters
    };
    assert!(!compares(OperatorTree::Intersect(vec![
        scored.clone(),
        residual()
    ])));
    assert!(!compares(OperatorTree::Intersect(vec![
        residual(),
        scored.clone()
    ])));
    let unrelated = OperatorTree::Intersect(vec![OperatorTree::Empty, OperatorTree::Empty]);
    assert!(!compares(OperatorTree::Union(vec![unrelated, residual()])));
    let ordered = OperatorTree::Intersect(vec![residual(), filter("other", Value::Int(2))]);
    assert!(compares(OperatorTree::Intersect(vec![scored, ordered])));
}

#[test]
fn a_union_costs_each_physical_index_scan_from_its_own_posting_count() {
    let probe = |_: &str, predicate: &Predicate| match predicate {
        Predicate::Equals(Value::Int(1)) => Ok(Some(1)),
        Predicate::Equals(Value::Int(2)) => Ok(Some(7)),
        _ => panic!("unexpected indexed predicate"),
    };
    let catalog = IndexCatalog {
        events: RefCell::default(),
        rows: vec![index()].into(),
        probe: Some(&probe),
    };
    let tree = OperatorTree::Union(vec![
        filter("id", Value::Int(1)),
        filter("id", Value::Int(2)),
    ]);
    let estimate =
        crate::retrieval_planning::estimate_operator_tree_access(&catalog, "docs", tree, true)
            .unwrap();
    assert_eq!(estimate.output_rows.to_bits(), 8.0_f64.to_bits());
    let costs = crate::CostEstimator::default();
    let expected = [1.0, 7.0]
        .map(|n| {
            costs
                .estimate_unary(crate::OperatorKind::IndexScan, n)
                .total()
        })
        .iter()
        .sum::<f64>();
    assert_eq!(estimate.cost.to_bits(), expected.to_bits());
    assert_eq!(
        catalog
            .events
            .borrow()
            .iter()
            .filter(|event| **event == "cardinality")
            .count(),
        2
    );
}

#[test]
fn unindexed_filter_discovery_does_not_copy_payloads_or_collect_nodes() {
    let catalog = IndexCatalog {
        events: RefCell::new(Vec::with_capacity(3)),
        rows: vec![index()].into(),
        probe: None,
    };
    let mut children: Vec<_> = (0..8192)
        .map(|_| filter("unindexed", Value::Null))
        .collect();
    children.push(filter(
        "x".repeat(4 * 1024 * 1024),
        Value::Str("y".repeat(4 * 1024 * 1024)),
    ));
    let tree = OperatorTree::Union(children);
    let allocation = allocation_counter::measure(|| {
        assert!(index_candidates(&catalog, "docs", &tree, None)
            .unwrap()
            .scans
            .is_empty());
    });
    assert!(allocation.bytes_total < 4096, "{allocation:?}");
    assert_eq!(
        *catalog.events.borrow(),
        ["has table", "resolve table", "list indexes"]
    );
}

#[test]
fn index_cardinality_borrows_the_original_filter_until_selection() {
    let tree = filter("id", Value::Str("x".repeat(4 * 1024 * 1024)));
    let OperatorTree::Filter {
        field, predicate, ..
    } = &tree
    else {
        unreachable!()
    };
    let probe = |observed_field: &str, observed_predicate: &Predicate| {
        assert_eq!(observed_field.as_ptr(), field.as_ptr());
        assert!(std::ptr::eq(observed_predicate, predicate));
        Ok(None)
    };
    let catalog = IndexCatalog {
        events: RefCell::new(Vec::with_capacity(4)),
        rows: vec![index()].into(),
        probe: Some(&probe),
    };
    let allocation = allocation_counter::measure(|| {
        assert!(index_candidates(&catalog, "docs", &tree, None)
            .unwrap()
            .scans
            .is_empty());
    });
    assert!(allocation.bytes_total < 4096, "{allocation:?}");
    assert_eq!(catalog.events.borrow().last(), Some(&"cardinality"));
}

#[test]
fn selected_candidate_retains_one_independent_payload_after_borrowed_costing() {
    let tree = filter("id", Value::Str("x".repeat(4 * 1024 * 1024)));
    let OperatorTree::Filter { predicate, .. } = &tree else {
        unreachable!()
    };
    let probe = |_: &str, observed: &Predicate| {
        assert!(std::ptr::eq(observed, predicate));
        Ok(Some(7))
    };
    let catalog = IndexCatalog {
        events: RefCell::new(Vec::with_capacity(4)),
        rows: vec![index()].into(),
        probe: Some(&probe),
    };
    let mut output = None;
    let allocation = allocation_counter::measure(|| {
        output = Some(index_candidates(&catalog, "docs", &tree, None).unwrap());
    });
    assert!(
        allocation.bytes_total < 4 * 1024 * 1024 + 4096,
        "{allocation:?}"
    );
    let output = output.unwrap().scans;
    assert_eq!(output.len(), 1);
    assert_eq!(output[0].index_name, "public.docs_id");
    assert_eq!(&output[0].predicate, predicate);
    let Predicate::Equals(Value::Str(text)) = &output[0].predicate else {
        unreachable!()
    };
    let address = text.as_ptr();
    drop(tree);
    let Predicate::Equals(Value::Str(text)) = &output[0].predicate else {
        unreachable!()
    };
    assert_eq!(text.len(), 4 * 1024 * 1024);
    assert_eq!(text.as_ptr(), address);
}

#[test]
fn index_candidate_failure_preserves_order_and_drops_partial_output_without_later_copies() {
    for code in ["53200", "57014", "XX001"] {
        let tree = OperatorTree::Union(vec![
            filter("id", Value::Int(1)),
            filter("id", Value::Int(2)),
            filter("id", Value::Str("x".repeat(4 * 1024 * 1024))),
        ]);
        let calls = Cell::new(0);
        let probe = |_: &str, predicate: &Predicate| {
            calls.set(calls.get() + 1);
            match predicate {
                Predicate::Equals(Value::Int(1)) => Ok(Some(7)),
                Predicate::Equals(Value::Int(2)) => Err(SQLError::Routine {
                    sqlstate: code.into(),
                    message: "candidate read failed".into(),
                }),
                _ => panic!("first error must stop later cardinality callbacks"),
            }
        };
        let catalog = IndexCatalog {
            events: RefCell::new(Vec::with_capacity(5)),
            rows: vec![index()].into(),
            probe: Some(&probe),
        };
        let allocation = allocation_counter::measure(|| {
            let error = index_candidates(&catalog, "docs", &tree, None).unwrap_err();
            assert_eq!(error.sqlstate(), Some(code));
            assert_eq!(error.to_string(), "candidate read failed");
        });
        assert!(allocation.bytes_total < 4096, "{code}: {allocation:?}");
        assert_eq!(allocation.bytes_current, 0, "{code}: {allocation:?}");
        assert_eq!(calls.get(), 2);
    }
}

#[test]
fn index_candidate_unwind_drops_partial_output_without_later_copies() {
    let tree = OperatorTree::Union(vec![
        filter("id", Value::Int(1)),
        filter("id", Value::Int(2)),
        filter("id", Value::Str("x".repeat(4 * 1024 * 1024))),
    ]);
    let calls = Cell::new(0);
    let probe = |_: &str, _: &Predicate| {
        calls.set(calls.get() + 1);
        if calls.get() == 2 {
            std::panic::resume_unwind(Box::new("candidate read unwind"));
        }
        Ok(Some(7))
    };
    let catalog = IndexCatalog {
        events: RefCell::new(Vec::with_capacity(5)),
        rows: vec![index()].into(),
        probe: Some(&probe),
    };
    let allocation = allocation_counter::measure(|| {
        let outcome = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
            index_candidates(&catalog, "docs", &tree, None)
        }));
        assert!(outcome.is_err());
    });
    assert!(allocation.bytes_total < 16 * 1024, "{allocation:?}");
    assert_eq!(allocation.bytes_current, 0, "{allocation:?}");
    assert_eq!(calls.get(), 2);
}
