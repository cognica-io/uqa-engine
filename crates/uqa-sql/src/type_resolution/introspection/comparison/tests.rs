//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::{ast::ColumnType, plan::ExpressionPlan, RowSchema, ScalarExpr};
use uqa_core::{
    memory::{MemoryBudget, ProductionControl},
    CancellationToken,
};

fn expression(source: &str) -> ScalarExpr {
    let crate::Statement::Select(mut query) = crate::compile(&format!("SELECT {source}"))
        .unwrap()
        .remove(0)
    else {
        panic!("SELECT expression")
    };
    ExpressionPlan::lower(query.projections.remove(0).expr).scalar
}

#[test]
fn quantified_arrays_compare_scalar_elements_across_ranks_and_catalog_vectors() {
    let schema = RowSchema::default();
    for sql in [
        "1 = ANY(ARRAY[[1,2],[3,4]])",
        "5 <> ALL(ARRAY[[1,2],[3,4]])",
        "1 = ANY('1 2'::int2vector)",
        "3 <> ALL('1 2'::oidvector)",
    ] {
        let source = expression(sql);
        assert_eq!(
            crate::scalar_type(&source, &schema, &[]).unwrap(),
            Some(ColumnType::Boolean),
            "{sql}"
        );
        let bound = crate::bind_type_introspection(source, &schema, &[]);
        assert_eq!(
            crate::scalar_type(&bound, &schema, &[]).unwrap(),
            Some(ColumnType::Boolean),
            "{sql}"
        );
    }
    let vector_array = ColumnType::Array(Box::new(ColumnType::Int2Vector));
    assert_eq!(
        crate::type_resolution::array_element_type(&vector_array),
        Some(&ColumnType::Int2Vector)
    );
}

#[test]
fn numeric_comparison_binding_retains_selected_casts_without_masking_exact_columns() {
    let schema = RowSchema::with_types(
        vec!["n".into(), "f".into()],
        vec![
            Some(ColumnType::BigInteger),
            Some(ColumnType::DoublePrecision),
        ],
    );
    let scalar = crate::bind_type_introspection(expression("n = f"), &schema, &[]);
    let ScalarExpr::Binary { lhs, rhs, .. } = scalar else {
        panic!("binary comparison")
    };
    assert!(matches!(*lhs, ScalarExpr::Cast { ref ty, .. } if ty == "pg_catalog.\"float8\""));
    assert!(matches!(*rhs, ScalarExpr::Column(ref name) if name == "f"));

    let scalar = crate::bind_type_introspection(expression("n = 1"), &schema, &[]);
    let ScalarExpr::Binary { lhs, rhs, .. } = scalar else {
        panic!("binary comparison")
    };
    assert!(matches!(*lhs, ScalarExpr::Column(ref name) if name == "n"));
    assert!(matches!(*rhs, ScalarExpr::Literal(_)));

    // `coerce_to_common_type` reads the `unknown` literal with the selected type's input function, so the operand is the numeric constant itself.
    let scalar = crate::bind_type_introspection(expression("'1' = 1.0"), &schema, &[]);
    let ScalarExpr::Binary { lhs, .. } = scalar else {
        panic!("binary comparison")
    };
    assert!(
        matches!(*lhs, ScalarExpr::TypedLiteral { ref ty, .. } if ty == "pg_catalog.\"numeric\"")
    );
}

#[test]
fn oid_alias_comparisons_relabel_their_operands_to_oid() {
    let schema = RowSchema::with_types(
        vec!["a".into(), "e".into()],
        vec![Some(ColumnType::Regclass), Some(ColumnType::Oid)],
    );
    // Both operands of `regclass <> regclass` are relabeled to the `oid` operator's operand type, as `RelabelType` nodes record it.
    let scalar =
        crate::bind_type_introspection(expression("a <> 'pg_class'::regclass"), &schema, &[]);
    let ScalarExpr::Binary { lhs, rhs, .. } = scalar else {
        panic!("binary comparison: {scalar:?}")
    };
    assert!(
        matches!(*lhs, ScalarExpr::Cast { ref ty, ref expr, .. } if ty == "pg_catalog.\"oid\"" && matches!(**expr, ScalarExpr::Column(_))),
        "{lhs:?}"
    );
    assert!(
        matches!(*rhs, ScalarExpr::Cast { ref ty, ref expr, .. } if ty == "pg_catalog.\"oid\"" && matches!(**expr, ScalarExpr::Cast { .. })),
        "{rhs:?}"
    );
    // An `oid` operand needs no relabel; an integer literal is cast to `oid`; an `unknown` literal is read as `oid`.
    let scalar = crate::bind_type_introspection(expression("a = e"), &schema, &[]);
    let ScalarExpr::Binary { lhs, rhs, .. } = scalar else {
        panic!("binary comparison: {scalar:?}")
    };
    assert!(
        matches!(*lhs, ScalarExpr::Cast { ref ty, .. } if ty == "pg_catalog.\"oid\""),
        "{lhs:?}"
    );
    assert!(
        matches!(*rhs, ScalarExpr::Column(ref name) if name == "e"),
        "{rhs:?}"
    );
    let scalar = crate::bind_type_introspection(expression("a <> 16384"), &schema, &[]);
    let ScalarExpr::Binary { rhs, .. } = scalar else {
        panic!("binary comparison: {scalar:?}")
    };
    assert!(
        matches!(*rhs, ScalarExpr::Cast { ref ty, ref expr, .. } if ty == "pg_catalog.\"oid\"" && matches!(**expr, ScalarExpr::Literal(_))),
        "{rhs:?}"
    );
    let scalar = crate::bind_type_introspection(expression("e <> '16384'"), &schema, &[]);
    let ScalarExpr::Binary { rhs, .. } = scalar else {
        panic!("binary comparison: {scalar:?}")
    };
    assert!(
        matches!(*rhs, ScalarExpr::TypedLiteral { ref ty, .. } if ty == "pg_catalog.\"oid\""),
        "{rhs:?}"
    );
}

#[test]
fn controlled_numeric_comparison_binding_preserves_operand_cast_ownership() {
    let schema = RowSchema::default();
    let budget = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let scalar = expression("9007199254740993::bigint = 9007199254740992::double precision");
    let expected = crate::bind_type_introspection(scalar.clone(), &schema, &[]);
    let crate::Statement::Select(mut query) =
        crate::compile("SELECT 9007199254740993::bigint = 9007199254740992::double precision")
            .unwrap()
            .remove(0)
    else {
        panic!("SELECT expression")
    };
    let input = ExpressionPlan::lower_column_budgeted(
        &query.projections.remove(0).expr,
        &budget,
        &token,
        &token,
    )
    .unwrap()
    .into();
    let bound = crate::bind_type_introspection_with_control(input, &schema, &[], &control).unwrap();
    assert_eq!(*bound, expected);
    assert!(budget.used() > 0);
    drop(bound);
    assert_eq!(budget.used(), 0);
}

#[test]
fn quantified_array_binding_keeps_the_selected_test_after_copy_and_restore() {
    use crate::expr::{eval_bound_builtin_function_call, EvalContext};
    use uqa_core::{ArrayValue, Value};
    let control = ProductionControl::uncontrolled();
    let schema = RowSchema::default();
    for (source, expected) in [
        ("'abc' ILIKE ANY(ARRAY['A%'])", true),
        ("'abc' LIKE ANY(ARRAY['A%'])", false),
        ("'abc' ~* ANY(ARRAY['A%'])", false),
        ("'abc' <> ALL(ARRAY['A%'])", true),
    ] {
        let bound = crate::bind_type_introspection(expression(source), &schema, &[]);
        let ScalarExpr::Func {
            binding: Some(binding),
            ..
        } = bound
        else {
            panic!("{source}")
        };
        let selected = binding
            .array_operator()
            .expect("resolved element predicate");
        let stored = serde_json::to_string(&binding).unwrap();
        let decoded =
            crate::ast::FunctionBinding::from_stored_json_with_control(&stored, &control).unwrap();
        let copied = decoded.clone_with_control(&control).unwrap();
        let restored = serde_json::from_str::<crate::ast::FunctionBinding>(&stored).unwrap();
        for candidate in [&binding, &*decoded, &*copied, &restored] {
            assert_eq!(candidate.array_operator(), Some(selected));
            let values = vec![
                (None, Value::Str("abc".into())),
                (
                    None,
                    Value::Array(ArrayValue::try_new(vec![Value::Str("A%".into())]).unwrap()),
                ),
                (None, Value::Str("changed spelling".into())),
            ];
            assert_eq!(
                eval_bound_builtin_function_call(candidate, values, &EvalContext::new(None, &[]))
                    .unwrap(),
                Value::Bool(expected),
                "{source}"
            );
        }
    }
}
