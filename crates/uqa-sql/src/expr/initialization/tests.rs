//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};

#[test]
fn case_initialization_defers_catalog_dependent_literal_equality() {
    use crate::catalog::{collations::C_COLLATION_OID, oids::FIRST_NORMAL_OBJECT_ID};
    let literal = |text: &str, oid| ScalarExpr::TypedLiteral {
        value: Value::Str(text.into()),
        ty: crate::ColumnType::Text.catalog_name(),
        bound_type: Some(crate::ColumnType::Text),
        collation_oid: Some(oid),
        composite_source: None,
        parameter_index: None,
    };
    let control = ProductionControl::uncontrolled();
    for (oid, expected) in [
        (C_COLLATION_OID, Some(false)),
        (FIRST_NORMAL_OBJECT_ID, None),
    ] {
        assert_eq!(
            literal_case_match(&literal("e", oid), &literal("É", oid), &control).unwrap(),
            expected
        );
        assert_eq!(
            literal_case_match(
                &literal("e", oid),
                &ScalarExpr::Literal(Value::Null),
                &control
            )
            .unwrap(),
            Some(false)
        );
    }
}

#[test]
fn short_circuit_initialization_follows_the_selected_operation() {
    use crate::ast::{ConditionalExpression, FunctionBinding, FunctionDispatch};

    let crate::Statement::Select(mut select) = crate::compile("SELECT coalesce('ready', lower(v))")
        .unwrap()
        .remove(0)
    else {
        panic!("expected SELECT")
    };
    let mut expression =
        crate::plan::ExpressionPlan::lower(select.projections.remove(0).expr).scalar;
    let syntax = FunctionBinding::dispatched(FunctionDispatch::Conditional(
        ConditionalExpression::Coalesce,
    ));
    let mut ordinary = FunctionBinding::builtin_by_name("pg_catalog.concat", None);
    ordinary.argument_types = vec!["text".into(), "text".into()];
    let mut shadow = ordinary.clone();
    shadow.name = "app.coalesce".into();
    shadow.object_id = Some([3; 16]);
    shadow.builtin = false;
    for (spelling, selected, visits_argument) in [
        ("display_label", syntax, false),
        ("coalesce", ordinary, true),
        ("app.coalesce", shadow, true),
    ] {
        let ScalarExpr::Func { name, binding, .. } = &mut expression else {
            panic!("expected function expression")
        };
        *name = spelling.into();
        *binding = Some(selected);
        let mut visited = false;
        visit(&expression, &mut |part| {
            visited |= matches!(part, ScalarExpr::Func { name, .. } if name == "lower");
            Ok(())
        })
        .unwrap();
        assert_eq!(visited, visits_argument, "{spelling}");
    }
}

#[test]
fn initialization_stops_when_a_callback_cancels_either_scope() {
    for cancel_original in [false, true] {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let memory = MemoryBudget::new(4096);
        let expression = ScalarExpr::Row(vec![
            ScalarExpr::Literal(Value::Int(1)),
            ScalarExpr::ScalarSubquery(0),
        ]);
        let mut visited = 0;
        let error = visit_with_control(
            &expression,
            &mut |_| {
                visited += 1;
                if visited == 2 {
                    if cancel_original {
                        original.cancel();
                    } else {
                        invoking.cancel();
                    }
                }
                Ok(())
            },
            &ProductionControl::new(&memory, &original, &invoking),
        )
        .unwrap_err();
        assert_eq!(error.sqlstate(), Some("57014"));
        assert_eq!(visited, 2);
        assert_eq!(memory.used(), 0);
    }
}
