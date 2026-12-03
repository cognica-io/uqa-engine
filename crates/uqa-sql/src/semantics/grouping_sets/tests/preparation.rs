//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};

#[test]
fn grouping_name_lookup_borrows_projection_labels_and_the_selected_expression() {
    let mut query = block("SELECT id AS ignored, n AS chosen, n AS chosen FROM t GROUP BY chosen");
    query.projections[0].alias = Some("x".repeat(4 << 20));
    let schema = input();
    let budget = MemoryBudget::new(4096);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&budget, &original, &invoking);
    let resolve = || {
        resolve_grouping_expression_reference_with_control(
            &Catalog,
            &query.group_by[0],
            &query.projections,
            &schema,
            None,
            &[],
            &control,
        )
    };
    let allocations = allocation_counter::measure(|| {
        assert!(std::ptr::eq(
            resolve().unwrap(),
            std::ptr::from_ref(&query.projections[1].expr)
        ));
    });
    assert_eq!(allocations.count_total, 0);
    assert_eq!(budget.used(), 0);
    invoking.cancel();
    assert_eq!(resolve().unwrap_err().sqlstate(), Some("57014"));
}

#[test]
fn grouping_expression_rewrites_retain_explicit_output_names() {
    let schema =
        RowSchema::with_qualified_types("t", vec!["n".into()], vec![Some(ColumnType::Integer)]);
    let measured = |size| {
        let mut query = block("SELECT n AS output, n FROM t GROUP BY n");
        query.projections[0].alias = Some("x".repeat(size));
        let mut prepared = None;
        let rewrite = allocation_counter::measure(|| {
            prepared = prepare_grouping_sets(&Catalog, &query, &schema, &[]).unwrap();
        });
        let prepared = prepared.unwrap();
        assert_eq!(prepared.projections[0].alias, query.projections[0].alias);
        assert!(prepared.projections[1].alias.is_none());
        assert_eq!(
            crate::semantics::projection_label_at(&prepared.projections[1]),
            "n"
        );
        let unchanged = allocation_counter::measure(|| {
            assert!(prepare_grouping_sets(&Catalog, &prepared, &schema, &[])
                .unwrap()
                .is_none());
        });
        // The independently owned result copies its explicit name once.
        (rewrite.bytes_total - size as u64, unchanged.bytes_total)
    };
    assert_eq!(measured(4), measured(4 << 20));
}

#[test]
fn unchanged_grouping_preparation_borrows_the_original_query() {
    let schema = input();
    let measured = |alias_size, predicate_size| {
        let mut query = block("SELECT n, count(*) AS label FROM t GROUP BY n");
        query.projections[1].alias = Some("x".repeat(alias_size));
        query.r#where = Some(ScalarExpr::Literal(Value::Str("y".repeat(predicate_size))));
        allocation_counter::measure(|| {
            assert!(prepare_grouping_sets(&Catalog, &query, &schema, &[])
                .unwrap()
                .is_none());
        })
        .bytes_total
    };
    let small = measured(4, 4);
    assert_eq!((measured(4 << 20, 4), measured(4, 4 << 20)), (small, small));
}

#[test]
fn grouping_rewrite_observes_each_parent_after_its_changed_children() {
    let query = block("SELECT sum(n + 1) FILTER (WHERE id > 0) OVER (PARTITION BY id ORDER BY n ROWS BETWEEN 2 PRECEDING AND CURRENT ROW) AS total FROM t");
    let replace = |node: &ScalarExpr| match node {
        ScalarExpr::Column(name) if name.as_str() == "n" => Some(ScalarExpr::Position(3)),
        ScalarExpr::Column(name) if name.as_str() == "id" => Some(ScalarExpr::Position(4)),
        _ => None,
    };
    let mut expected = query.projections[0].expr.clone();
    let mut expected_visits = Vec::new();
    crate::plan::rewrite_scalar_expression(&mut expected, &mut |node| {
        expected_visits.push(node.clone());
        if let Some(value) = replace(node) {
            *node = value;
        }
    });
    assert!(expected_visits.len() > 8);
    let memory = MemoryBudget::new(1 << 20);
    let cancel = CancellationToken::new();
    let control = ProductionControl::new(&memory, &cancel, &cancel);
    let mut prepared = super::super::preparation::Preparation::new(&query, control);
    let mut visits = Vec::new();
    prepared
        .rewrite(crate::plan::QueryScalarSlot::Projection(0), |_, node| {
            visits.push(node.clone());
            Ok(replace(node)
                .map(|value| value.copy_for_rewrite(&control))
                .transpose()?)
        })
        .unwrap();
    assert_eq!(visits, expected_visits);
    assert_eq!(prepared.block().projections[0].expr, expected);
    assert_eq!(
        prepared.block().projections[0].alias.as_deref(),
        Some("total")
    );
    drop(prepared);
    assert_eq!(memory.used(), 0);
}

#[test]
fn grouping_preparation_admits_changed_blocks_and_observes_both_cancellations() {
    let mut query = block("SELECT n, count(*) AS label FROM t GROUP BY n");
    query.projections[1].alias = Some("x".repeat(4 << 20));
    let plain = input();
    let qualified =
        RowSchema::with_qualified_types("t", vec!["n".into()], vec![Some(ColumnType::Integer)]);
    let budget = MemoryBudget::new(64 << 10);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&budget, &original, &invoking);
    let unchanged =
        prepare_grouping_sets_with_control(&Catalog, &query, &plain, &[], &control).unwrap();
    assert!(std::ptr::eq(unchanged.as_ref(), std::ptr::from_ref(&query)));
    assert_eq!(budget.used(), 0);
    let allocations = allocation_counter::measure(|| {
        let result =
            prepare_grouping_sets_with_control(&Catalog, &query, &qualified, &[], &control);
        assert_eq!(result.err().unwrap().sqlstate(), Some("53200"));
    });
    assert!(allocations.bytes_total < 256 << 10, "{allocations:?}");
    assert_eq!(budget.used(), 0);
    for cancel_original in [false, true] {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        if cancel_original {
            original.cancel();
        } else {
            invoking.cancel();
        }
        let control = ProductionControl::new(&budget, &original, &invoking);
        let result = prepare_grouping_sets_with_control(&Catalog, &query, &plain, &[], &control);
        assert_eq!(result.err().unwrap().sqlstate(), Some("57014"));
        assert_eq!(budget.used(), 0);
    }
    let budget = MemoryBudget::new(32 << 20);
    let control = ProductionControl::new(&budget, &original, &invoking);
    let changed =
        prepare_grouping_sets_with_control(&Catalog, &query, &qualified, &[], &control).unwrap();
    assert_eq!(changed.projections[1].alias, query.projections[1].alias);
    assert!(
        matches!(&changed.group_by[0], ScalarExpr::QualifiedColumn { qualifier, column } if qualifier == "t" && column.as_str() == "n")
    );
    assert!(budget.used() >= 4 << 20);
    drop(changed);
    assert_eq!(budget.used(), 0);
}
