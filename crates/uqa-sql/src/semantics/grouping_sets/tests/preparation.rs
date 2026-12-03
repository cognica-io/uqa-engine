//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::plan::QueryBlockInput;
use uqa_core::{
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};

#[test]
fn grouped_rewrites_retain_only_their_required_input() {
    let schema =
        RowSchema::with_qualified_types("t", vec!["n".into()], vec![Some(ColumnType::Integer)]);
    let query = block("SELECT n, count(*) FROM t WHERE n > 0 GROUP BY n ORDER BY n");
    let memory = MemoryBudget::new(64 << 10);
    let cancel = CancellationToken::new();
    let tracked = ProductionControl::new(&memory, &cancel, &cancel);
    for control in [tracked, ProductionControl::uncontrolled()] {
        let complete = prepare_grouping_sets_with_control(&Catalog, &query, &schema, &[], &control)
            .unwrap()
            .unwrap();
        let filtered = QueryBlockInput::after_filter(&query)
            .prepare_grouping_sets(&Catalog, &schema, &[], &control)
            .unwrap()
            .unwrap();
        let mut expected = serde_json::to_value(complete.as_ref()).unwrap();
        assert_eq!(expected["from"], serde_json::to_value(&query.from).unwrap());
        assert_eq!(complete.r#where, query.r#where);
        expected["from"] = serde_json::Value::Null;
        expected["where"] = serde_json::Value::Null;
        assert_eq!(serde_json::to_value(filtered.as_ref()).unwrap(), expected);

        let locking = block("SELECT n FROM t WHERE n > 0 FOR UPDATE");
        let recheck = QueryBlockInput::after_filter(&locking)
            .copy_for_rewrite(&control)
            .unwrap();
        let RelationalPlan::QueryBlock(recheck) = &recheck.root else {
            panic!("query block")
        };
        assert_eq!(
            serde_json::to_value(recheck.as_ref()).unwrap(),
            serde_json::to_value(&locking).unwrap()
        );
    }
    assert_eq!(memory.used(), 0);
}

#[test]
fn grouped_set_rewrites_borrow_the_applied_predicate() {
    let mut query = block(
        "SELECT generate_series(1,2), count(*) FROM t WHERE n > 0 GROUP BY generate_series(1,2)",
    );
    query.r#where = Some(ScalarExpr::IsNull {
        expr: Box::new(ScalarExpr::Literal(Value::Str("x".repeat(4 << 20)))),
        negated: true,
    });
    let memory = MemoryBudget::new(64 << 10);
    let cancel = CancellationToken::new();
    let control = ProductionControl::new(&memory, &cancel, &cancel);
    let schema = input();
    let complete = crate::semantics::sets::rewrite::prepare_group_set_projection_with_control(
        &Catalog,
        &Catalog,
        &query,
        &schema,
        &[],
        &control,
    );
    assert_eq!(complete.err().unwrap().sqlstate(), Some("53200"));
    assert_eq!(memory.used(), 0);
    let mut result = None;
    let allocation = allocation_counter::measure(|| {
        result = Some(
            QueryBlockInput::after_filter(&query).prepare_group_set_projection(
                &Catalog,
                &Catalog,
                &schema,
                &[],
                &control,
            ),
        );
    });
    let filtered = result.unwrap().unwrap().unwrap();
    assert!(allocation.bytes_total < 256 << 10, "{allocation:?}");
    assert!(filtered.statement.from.is_none() && filtered.statement.r#where.is_none());
    let (column, argument) = filtered.projections().next().unwrap();
    assert!(std::ptr::eq(argument, query.group_by.first().unwrap()));
    assert!(
        matches!(filtered.statement.group_by[0], ScalarExpr::InternalColumn(key) if key == column)
    );
    drop(filtered);
    assert_eq!(memory.used(), 0);
}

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
    let mut prepared = super::super::preparation::Preparation::new(
        crate::plan::QueryBlockInput::complete(&query),
        control,
    );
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
    assert!(unchanged.is_none());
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
    let changed = prepare_grouping_sets_with_control(&Catalog, &query, &qualified, &[], &control)
        .unwrap()
        .unwrap();
    assert_eq!(changed.projections[1].alias, query.projections[1].alias);
    assert!(
        matches!(&changed.group_by[0], ScalarExpr::QualifiedColumn { qualifier, column } if qualifier == "t" && column.as_str() == "n")
    );
    assert!(changed.reserved_bytes() >= 4 << 20);
    assert_eq!(budget.used(), changed.reserved_bytes());
    let syntax = uqa_core::memory::AllocationUsage::measure(changed.as_ref(), &control).unwrap();
    assert_eq!(
        changed.reserved_bytes(),
        size_of::<QueryBlockPlan>() + syntax.allocated_bytes
    );
    drop(changed);
    assert_eq!(budget.used(), 0);
}

#[test]
fn grouping_serializes_a_probe_only_for_computed_keys() {
    use super::super::production::GroupingKey;
    let schema = input();
    let budget = MemoryBudget::new(16 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let value = ScalarExpr::Literal(Value::Str("\n".repeat(64 << 10)));
    let identity = GroupingKey::new(&Catalog, &value, &schema, &[], &control).unwrap();
    let different = GroupingKey::new(
        &Catalog,
        &ScalarExpr::Literal(Value::Bool(true)),
        &schema,
        &[],
        &control,
    )
    .unwrap();
    let column = GroupingKey::Position(1);
    let find = |keys: &[&GroupingKey<_>], expected| {
        allocation_counter::measure(|| {
            let found = GroupingKey::first_match(
                &Catalog,
                &value,
                &schema,
                &[],
                &control,
                keys.iter().copied().enumerate(),
            )
            .unwrap();
            assert_eq!(found, expected);
        })
    };
    let positional = find(&[&column], None);
    let computed = find(&[&identity], Some(0));
    assert!(computed.bytes_total >= positional.bytes_total + (64 << 10));
    assert_eq!(
        find(&[&column, &different, &different, &identity], Some(3)).bytes_total,
        computed.bytes_total
    );

    let cast = block("SELECT n::integer, 'invalid'::integer FROM t");
    let probe = |index: usize| {
        GroupingKey::first_match(
            &Catalog,
            &cast.projections[index].expr,
            &schema,
            &[],
            &control,
            std::iter::once((1, &column)),
        )
    };
    assert_eq!(probe(0).unwrap(), Some(1));
    assert_eq!(probe(1).unwrap_err().sqlstate(), Some("22P02"));
}

#[test]
fn grouped_set_inputs_borrow_each_expression_and_admit_the_rewritten_block() {
    use crate::semantics::sets::rewrite::{
        prepare_group_set_projection, prepare_group_set_projection_with_control,
    };
    let mut query = block("SELECT generate_series(1,2), count(*) AS total, 7 GROUP BY GROUPING SETS ((generate_series(1,2)), (generate_series(1,2))) HAVING count(*) > 0 ORDER BY generate_series(1,2)");
    query.projections[0].alias = None;
    query.projections[2].alias = None;
    let schema = RowSchema::default();
    let ordinary = |query: &QueryBlockPlan| {
        let mut prepared = None;
        let allocations = allocation_counter::measure(|| {
            prepared =
                prepare_group_set_projection(&Catalog, &Catalog, query, &schema, &[]).unwrap();
        });
        let result = prepared.unwrap();
        assert_eq!(result.projections.len(), 1);
        assert_eq!(
            result.statement.projections[0].alias.as_deref(),
            Some("generate_series")
        );
        assert_eq!(
            result.statement.projections[1].alias,
            query.projections[1].alias
        );
        assert_eq!(
            result.statement.projections[2].alias.as_deref(),
            Some("?column?")
        );
        allocations.bytes_total
    };
    query.projections[1].alias = Some("x".repeat(4));
    let small = ordinary(&query);
    query.projections[1].alias = Some("x".repeat(4 << 20));
    assert_eq!(ordinary(&query) - small, (4 << 20) - 4);

    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let budget = MemoryBudget::new(64 << 10);
    let control = ProductionControl::new(&budget, &original, &invoking);
    let allocations = allocation_counter::measure(|| {
        let result = prepare_group_set_projection_with_control(
            &Catalog,
            &Catalog,
            &query,
            &schema,
            &[],
            &control,
        );
        assert_eq!(result.err().unwrap().sqlstate(), Some("53200"));
    });
    assert!(allocations.bytes_total < 256 << 10, "{allocations:?}");
    assert_eq!(budget.used(), 0);
    invoking.cancel();
    let result = prepare_group_set_projection_with_control(
        &Catalog,
        &Catalog,
        &query,
        &schema,
        &[],
        &control,
    );
    assert_eq!(result.err().unwrap().sqlstate(), Some("57014"));

    let budget = MemoryBudget::new(32 << 20);
    let control = ProductionControl::new(&budget, &original, &original);
    let output = prepare_group_set_projection_with_control(
        &Catalog,
        &Catalog,
        &query,
        &schema,
        &[],
        &control,
    )
    .unwrap()
    .unwrap();
    let (column, input) = {
        let mut projections = output.projections();
        assert_eq!(projections.len(), 1);
        projections.next().unwrap()
    };
    let first = query
        .group_by
        .iter()
        .chain(query.grouping_sets.iter().flatten())
        .next()
        .unwrap();
    assert!(std::ptr::eq(input, first));
    assert!(
        matches!(output.statement.projections[0].expr, ScalarExpr::InternalColumn(key) if key == column)
    );
    assert!(output
        .statement
        .grouping_sets
        .iter()
        .flatten()
        .all(|expr| matches!(expr, ScalarExpr::InternalColumn(key) if *key == column)));
    assert!(
        matches!(output.statement.order_by[0].expr, ScalarExpr::InternalColumn(key) if key == column)
    );
    drop(output);
    assert_eq!(budget.used(), 0);
}
