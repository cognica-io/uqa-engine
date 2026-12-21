//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Group expression identity preserves the analyzed literal type and representation.

use super::*;

#[test]
fn analyzed_composite_rows_keep_complete_grouping_identity() {
    let row = ScalarExpr::CompositeRow {
        items: vec![ScalarExpr::Column("n".into())],
        binding: crate::ast::CompositeRowBinding {
            layout: None,
            ty: "composite#20001".into(),
            attributes: vec![1],
            argument_types: Some(vec![crate::ColumnType::Integer]),
        },
        bound_type: None,
    };
    assert!(exprs_match(&row, &row.clone()));
    let mut other = row.clone();
    let ScalarExpr::CompositeRow { binding, .. } = &mut other else {
        unreachable!()
    };
    binding.attributes[0] = 2;
    assert!(!exprs_match(&row, &other));
    let mut other = row.clone();
    let ScalarExpr::CompositeRow { binding, .. } = &mut other else {
        unreachable!()
    };
    binding.argument_types = Some(vec![crate::ColumnType::BigInteger]);
    assert!(!exprs_match(&row, &other));
    let mut other = row.clone();
    let ScalarExpr::CompositeRow { items, .. } = &mut other else {
        unreachable!()
    };
    items[0] = ScalarExpr::Column("m".into());
    assert!(!exprs_match(&row, &other));
}

#[test]
fn ordering_expressions_keep_structural_group_identity() {
    for (left, right, expected) in [
        ("n IS NULL", "n IS NULL", true),
        ("n IS NOT NULL", "n IS NULL", false),
        ("n IS NOT NULL", "m IS NOT NULL", false),
        ("n BETWEEN 1 AND 3", "n BETWEEN 1 AND 3", true),
        ("n BETWEEN 1 AND 3", "n BETWEEN 1 AND 4", false),
        ("n IN (1, 2)", "n IN (1, 2)", true),
        ("n IN (1, 2)", "n NOT IN (1, 2)", false),
        ("n IN (1, 2)", "n IN (2, 1)", false),
        ("CASE n WHEN 1 THEN 2 END", "CASE n WHEN 1 THEN 2 END", true),
        (
            "CASE n WHEN 1 THEN 2 END",
            "CASE m WHEN 1 THEN 2 END",
            false,
        ),
        (
            "CASE WHEN n IS NULL THEN 2 END",
            "CASE WHEN n IS NULL THEN 2 ELSE 3 END",
            false,
        ),
        (
            "CASE WHEN n IS NULL THEN 2 END",
            "CASE WHEN n IS NULL THEN 3 END",
            false,
        ),
        ("ARRAY[n]", "ARRAY[n]", true),
        ("ROW(n, 0)", "ROW(n, 0)", true),
        ("ROW(ARRAY[n], 0)", "ROW(ARRAY[n], 0)", true),
        ("ARRAY[n, 0]", "ARRAY[0, n]", false),
        ("ARRAY[n]", "ARRAY[n, 0]", false),
        ("ROW(n, 0)", "ROW(n, 1)", false),
        ("ROW(n, 0)", "ROW(n, 0.0)", false),
        ("ARRAY[n]", "ROW(n)", false),
        ("pg_typeof(t.*)", "pg_typeof(t.*)", true),
        ("pg_typeof(a.*)", "pg_typeof(b.*)", false),
        ("ROW(t.*)", "ROW(t.*)", true),
    ] {
        let sql = format!("SELECT DISTINCT ON ({left}) n FROM t ORDER BY {right},n");
        let plan = crate::plan::UnifiedPlan::lower(crate::compile(&sql).unwrap().remove(0));
        let crate::plan::UnifiedPlan::Query(query) = plan else {
            unreachable!()
        };
        let crate::plan::RelationalPlan::QueryBlock(block) = query.root else {
            unreachable!()
        };
        assert_eq!(
            exprs_match(&block.distinct_on[0], &block.order_by[0].expr),
            expected,
            "{sql}"
        );
    }
}

#[test]
fn builtin_aggregate_identity_distinguishes_qualification_and_scalar_overloads() {
    let call = |name: &str, binding| ScalarExpr::Func {
        order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
        name: name.into(),
        binding,
        args: vec![ScalarExpr::Literal(Value::Int(1))],
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    };
    for name in ["sum", "pg_catalog.sum", "PG_CATALOG.SUM"] {
        assert!(is_builtin_aggregate(&call(name, None)), "{name}");
    }
    assert!(!is_builtin_aggregate(&call("public.sum", None)));
    let mut binding = crate::ast::FunctionBinding {
        object_id: Some([1; 16]),
        builtin_oid: None,
        name: "public.sum".into(),
        argument_types: vec!["integer".into()],
        builtin: false,
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    };
    assert!(!is_builtin_aggregate(&call("sum", Some(binding.clone()))));
    binding.object_id = None;
    binding.name = "pg_catalog.sum".into();
    binding.builtin = true;
    assert!(is_builtin_aggregate(&call("sum", Some(binding))));
}

#[test]
fn grouped_expression_identity_includes_the_written_ordering_syntax() {
    let call = |syntax| ScalarExpr::Func {
        name: "sum".into(),
        binding: None,
        args: vec![ScalarExpr::Column("value".into())],
        distinct: false,
        order_by: Vec::new(),
        order_syntax: syntax,
        filter: None,
    };
    let ordinary = call(crate::ast::FunctionOrderSyntax::Ordinary);
    assert!(exprs_match(&ordinary, &ordinary));
    for syntax in [
        crate::ast::FunctionOrderSyntax::WithinGroup,
        crate::ast::FunctionOrderSyntax::Legacy,
    ] {
        assert!(!exprs_match(&ordinary, &call(syntax)));
    }
}

fn decimal(text: &str) -> Value {
    Value::Decimal(uqa_core::DecimalValue::parse(text).unwrap())
}

#[test]
fn grouped_expression_slots_match_the_complete_key_before_its_inputs() {
    let input = ScalarExpr::Column("n".into());
    let computed = ScalarExpr::Binary {
        op: crate::ast::BinaryOp::Add,
        lhs: Box::new(input.clone()),
        rhs: Box::new(ScalarExpr::Literal(decimal("1.0"))),
    };
    let relation = crate::ast::InternalRelationId::allocate();
    let rewritten =
        compile_group_slots(&computed, &[input, computed.clone()], relation, 3).unwrap();
    assert_eq!(rewritten, ScalarExpr::InternalColumn(relation.column(4)));
}

#[test]
fn absent_group_keys_become_null_without_changing_aggregate_arguments() {
    let plan = crate::plan::UnifiedPlan::lower(crate::compile(
        "SELECT n + 1.0 AS shifted, sum(n + 1.0) FROM t GROUP BY GROUPING SETS ((n, n + 1.0), (n)) HAVING n + 1.0 IS NULL"
    ).unwrap().remove(0));
    let crate::plan::UnifiedPlan::Query(query) = plan else {
        unreachable!()
    };
    let crate::plan::RelationalPlan::QueryBlock(statement) = query.root else {
        unreachable!()
    };
    let active =
        select_grouping_set(&|_: &str| false, &statement, &statement.grouping_sets[1]).unwrap();
    assert!(matches!(
        active.projections[0].expr,
        ScalarExpr::Literal(Value::Null)
    ));
    assert_eq!(active.projections[1].expr, statement.projections[1].expr);
    assert!(
        matches!(active.having, Some(ScalarExpr::IsNull { expr, negated: false }) if matches!(*expr, ScalarExpr::Literal(Value::Null)))
    );
}

#[test]
fn selecting_a_grouping_set_borrows_the_other_keys() {
    let measured = |size| {
        let sql = "SELECT count(n) AS total FROM t WHERE n > 0 GROUP BY GROUPING SETS ((1+2), ()) ORDER BY total";
        let crate::plan::UnifiedPlan::Query(query) =
            crate::plan::UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0))
        else {
            panic!("expected SELECT");
        };
        let crate::plan::RelationalPlan::QueryBlock(mut block) = query.root else {
            panic!("expected a query block");
        };
        block.grouping_sets[0][0] = ScalarExpr::Literal(Value::Str("x".repeat(size)));
        let mut selected = None;
        let allocation = allocation_counter::measure(|| {
            selected = Some(
                select_grouping_set(&|_: &str| false, &block, &block.grouping_sets[1]).unwrap(),
            );
        });
        let selected = selected.unwrap();
        assert!(selected.group_by.is_empty());
        assert_eq!(selected.grouping_sets.capacity(), 0);
        assert!(selected.from.is_some());
        assert_eq!(selected.r#where, block.r#where);
        assert_eq!(selected.projections[0].expr, block.projections[0].expr);
        assert_eq!(selected.projections[0].alias.as_deref(), Some("total"));
        assert_eq!(selected.order_by[0].expr, block.order_by[0].expr);

        let nonempty =
            select_grouping_set(&|_: &str| false, &block, &block.grouping_sets[0]).unwrap();
        assert_eq!(nonempty.group_by, block.grouping_sets[0]);
        assert!(nonempty.grouping_sets.is_empty());
        allocation.bytes_total
    };
    assert_eq!(measured(4), measured(4 << 20));
}

#[test]
fn decimal_literal_identity_matches_its_clone_without_erasing_scale() {
    for text in ["1.0", "1.00", "1e0", "1.00e1", "-0.00", "NaN", "Infinity"] {
        let expression = ScalarExpr::Literal(decimal(text));
        assert!(exprs_match(&expression, &expression.clone()), "{text}");
    }
    for (left, right, expected) in [
        ("1.0", "1.00", false),
        ("1e0", "1.", true),
        ("1.00e1", "10.0", true),
        ("1.00e1", "10.", false),
        ("-0.0", "0.0", true),
    ] {
        assert_eq!(literals_equal(&decimal(left), &decimal(right)), expected);
        assert_eq!(literals_equal(&decimal(right), &decimal(left)), expected);
    }
    for value in [Value::Int(1), Value::Float(1.0), Value::Str("1.0".into())] {
        assert!(!literals_equal(&decimal("1.0"), &value));
        assert!(!literals_equal(&value, &decimal("1.0")));
    }
}

#[test]
fn typed_literal_identity_retains_the_declared_type_and_datum() {
    let expression = |value, ty: &str| ScalarExpr::TypedLiteral {
        collation_oid: None,
        composite_source: None,
        value,
        ty: ty.into(),
        bound_type: None,
        parameter_index: None,
    };
    let value = expression(decimal("1.0"), "numeric");
    assert!(exprs_match(&value, &value.clone()));
    assert!(!exprs_match(
        &value,
        &expression(decimal("1.00"), "numeric")
    ));
    assert!(!exprs_match(
        &expression(Value::Null, "integer"),
        &expression(Value::Null, "bigint")
    ));
    assert!(!exprs_match(
        &expression(Value::Int(1), "integer"),
        &ScalarExpr::Literal(Value::Int(1))
    ));
    let first = ScalarExpr::TypedLiteral {
        collation_oid: None,
        composite_source: None,
        value: decimal("1.0"),
        ty: "numeric".into(),
        bound_type: None,
        parameter_index: Some(1),
    };
    let second = ScalarExpr::TypedLiteral {
        collation_oid: None,
        composite_source: None,
        value: decimal("1.0"),
        ty: "numeric".into(),
        bound_type: None,
        parameter_index: Some(2),
    };
    assert!(exprs_match(&first, &first.clone()));
    assert!(!exprs_match(&first, &second));
}

#[test]
fn composite_literals_with_equal_current_values_keep_distinct_original_datums() {
    use crate::expr::composites::{
        CompositeAttribute, CompositeConstantSource, CompositeTypeDescriptor,
    };
    let expression = |original: &str| ScalarExpr::TypedLiteral {
        value: Value::Record(vec![("a".into(), Value::Bool(true))].into()),
        ty: "composite#20001".into(),
        bound_type: None,
        parameter_index: None,
        collation_oid: None,
        composite_source: Some(Box::new(CompositeConstantSource {
            value: Value::Record(vec![("a".into(), Value::Str(original.into()))].into()),
            descriptors: vec![CompositeTypeDescriptor {
                dropped: Vec::new(),
                type_oid: 20_001,
                relation_oid: 20_003,
                attributes: vec![CompositeAttribute {
                    collation_oid: None,
                    name: "a".into(),
                    ty: crate::ColumnType::InternalChar,
                    number: 1,
                }],
            }],
        })),
    };
    let first = expression("A");
    assert!(exprs_match(&first, &first.clone()));
    assert!(!exprs_match(&first, &expression("B")));
}

#[test]
fn typed_literal_identity_preserves_selected_collation() {
    let literal = |oid| ScalarExpr::TypedLiteral {
        value: Value::Str("x".into()),
        ty: "text".into(),
        bound_type: Some(crate::ColumnType::Text),
        parameter_index: None,
        composite_source: None,
        collation_oid: Some(oid),
    };
    assert!(exprs_match(&literal(950), &literal(950)));
    assert!(!exprs_match(&literal(950), &literal(951)));
}

#[test]
fn equal_values_keep_distinct_grouping_set_targets() {
    let crate::plan::UnifiedPlan::Query(query) = crate::plan::UnifiedPlan::lower(
        crate::compile("SELECT 2 AS a,2 AS b,2 AS independent GROUP BY GROUPING SETS ((1),(2),())")
            .unwrap()
            .remove(0),
    ) else {
        panic!("query")
    };
    let crate::plan::RelationalPlan::QueryBlock(mut block) = query.root else {
        panic!("block")
    };
    let value = block.projections[0].expr.clone();
    block.grouping_sets = vec![vec![value.clone()], vec![value.clone()], vec![]];
    block.grouping_targets = vec![vec![Some(0)], vec![Some(1)], vec![]];
    for set in 0..block.grouping_sets.len() {
        let query = select_grouping_set_at(&|_: &str| false, &block, set).unwrap();
        assert!(query.grouping_targets.is_empty());
        for (slot, projection) in query.projections.iter().enumerate() {
            if slot == set || slot == 2 {
                assert_eq!(projection.expr, value);
            } else {
                assert!(matches!(projection.expr, ScalarExpr::Literal(Value::Null)));
            }
        }
    }
}
