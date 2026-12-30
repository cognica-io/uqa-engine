//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::placement::{set_valued_call_error, SetPlacement};
use super::static_setness::{builtin_call_returns_set, expression_may_return_set_statically};
use super::validation::validate_query_set_contexts;
use crate::ast::{FunctionBinding, FunctionDispatch};
use crate::plan::{QueryBlockPlan, RelationalPlan, UnifiedPlan};
use crate::{ColumnType, FunctionTypeResolver, RowSchema, SQLError};

struct NoRoutines;

impl FunctionTypeResolver for NoRoutines {
    fn resolve_function_type(
        &self,
        _: &str,
        _: Option<&FunctionBinding>,
        _: &[Option<String>],
        _: &[Option<ColumnType>],
        _: bool,
    ) -> Result<Option<ColumnType>, SQLError> {
        Ok(None)
    }
}

impl crate::routines::RoutineResolution for NoRoutines {}

impl crate::plan::AggregateClassifier for NoRoutines {
    fn is_registered_aggregate(&self, _: &str) -> bool {
        false
    }
}

fn builtin(name: &str) -> FunctionBinding {
    FunctionBinding {
        object_id: None,
        builtin_oid: None,
        name: name.into(),
        argument_types: vec!["text".into(), "text".into()],
        builtin: true,
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    }
}

fn block(sql: &str) -> QueryBlockPlan {
    let UnifiedPlan::Query(query) = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0))
    else {
        panic!("query")
    };
    let RelationalPlan::QueryBlock(block) = query.root else {
        panic!("query block")
    };
    *block
}

#[test]
fn placements_report_postgresql_expression_kinds() {
    for (placement, context) in [
        (SetPlacement::JoinCondition, "JOIN conditions"),
        (SetPlacement::Where, "WHERE"),
        (SetPlacement::Having, "HAVING"),
        (SetPlacement::Filter, "FILTER"),
        (
            SetPlacement::WindowFrame(crate::ast::FrameMode::Rows),
            "window definitions",
        ),
        (SetPlacement::Update, "UPDATE"),
        (SetPlacement::Limit, "LIMIT"),
        (SetPlacement::Offset, "OFFSET"),
        (SetPlacement::Returning, "RETURNING"),
        (SetPlacement::Values, "VALUES"),
        (SetPlacement::MergeWhen, "MERGE WHEN conditions"),
        (SetPlacement::IndexExpression, "index expressions"),
        (SetPlacement::IndexPredicate, "index predicates"),
        (SetPlacement::ExecuteParameter, "EXECUTE parameters"),
        (SetPlacement::TriggerWhen, "trigger WHEN conditions"),
        (SetPlacement::CallArgument, "CALL arguments"),
    ] {
        for nested in [false, true] {
            let error = placement.admit(nested).unwrap_err();
            assert_eq!(error.sqlstate(), Some("0A000"));
            assert_eq!(
                error.to_string(),
                format!("set-returning functions are not allowed in {context}")
            );
        }
    }
    SetPlacement::Expanding.admit(true).unwrap();
    SetPlacement::FromFunction.admit(false).unwrap();
    assert_eq!(
        SetPlacement::FromFunction
            .admit(true)
            .unwrap_err()
            .to_string(),
        "set-returning functions must appear at top level of FROM"
    );
    let error = set_valued_call_error();
    assert_eq!(error.sqlstate(), Some("0A000"));
    assert_eq!(
        error.to_string(),
        "set-valued function called in context that cannot accept a set"
    );
}

#[test]
fn scalar_evaluation_recognizes_built_in_set_returning_calls() {
    assert!(builtin_call_returns_set(
        "regexp_matches",
        Some(&builtin("pg_catalog.regexp_matches"))
    ));
    assert!(builtin_call_returns_set("generate_series", None));
    assert!(builtin_call_returns_set("PG_CATALOG.UNNEST", None));
    assert!(!builtin_call_returns_set(
        "regexp_match",
        Some(&builtin("pg_catalog.regexp_match"))
    ));
    let mut user = builtin("public.regexp_matches");
    user.builtin = false;
    assert!(!builtin_call_returns_set("regexp_matches", Some(&user)));
    assert!(!builtin_call_returns_set(
        "regexp_matches",
        Some(&FunctionBinding::dispatched(FunctionDispatch::IsDistinct))
    ));
    assert!(!builtin_call_returns_set(
        "coalesce",
        Some(&FunctionBinding::polymorphic_builtin_syntax("coalesce"))
    ));
}

#[test]
fn static_classification_finds_calls_outside_subqueries() {
    for (sql, expected) in [
        ("SELECT abs(generate_series(1, 2))", true),
        ("SELECT ARRAY[regexp_matches('a', 'a')]", true),
        ("SELECT (SELECT generate_series(1, 2))", false),
        ("SELECT abs(1)", false),
    ] {
        let block = block(sql);
        assert_eq!(
            expression_may_return_set_statically(&NoRoutines, &block.projections[0].expr),
            expected,
            "{sql}"
        );
    }
}

fn validate(sql: &str) -> Result<(), SQLError> {
    validate_query_set_contexts(
        &NoRoutines,
        &NoRoutines,
        &block(sql),
        &RowSchema::default(),
        &[],
    )
}

#[test]
fn conditional_set_operands_follow_the_selected_operation() {
    let mut query = block("SELECT coalesce(generate_series(1, 2), 0)");
    let validate = |query: &QueryBlockPlan| {
        validate_query_set_contexts(&NoRoutines, &NoRoutines, query, &RowSchema::default(), &[])
    };
    let crate::ScalarExpr::Func { name, .. } = &mut query.projections[0].expr else {
        panic!("expected the parsed conditional expression");
    };
    *name = "display_name".into();
    assert_eq!(validate(&query).unwrap_err().sqlstate(), Some("0A000"));
    let crate::ScalarExpr::Func { name, binding, .. } = &mut query.projections[0].expr else {
        unreachable!();
    };
    *name = "coalesce".into();
    let mut routine = builtin("public.coalesce");
    routine.builtin = false;
    *binding = Some(routine);
    validate(&query).unwrap();
}

#[test]
fn execution_validation_checks_inner_constructs_first_with_postgresql_diagnostics() {
    let hint =
        Some("You might be able to move the set-returning function into a LATERAL FROM item.");
    for (sql, sqlstate, message, expected_hint) in [
        (
            "SELECT CASE WHEN true THEN generate_series(1, 2) END",
            "0A000",
            "set-returning functions are not allowed in CASE",
            hint,
        ),
        (
            "SELECT CASE WHEN generate_series(0, 1)::boolean THEN 1 END",
            "42804",
            "argument of CASE/WHEN must not return a set",
            None,
        ),
        (
            "SELECT coalesce(generate_series(1, 2), 0)",
            "0A000",
            "set-returning functions are not allowed in COALESCE",
            hint,
        ),
        (
            "SELECT sum(CASE WHEN true THEN generate_series(1, 2) END)",
            "0A000",
            "set-returning functions are not allowed in CASE",
            hint,
        ),
        (
            "SELECT sum(generate_series(1, 2))",
            "0A000",
            "aggregate function calls cannot contain set-returning function calls",
            hint,
        ),
        (
            "SELECT count(*) FILTER (WHERE generate_series(1, 2) > 0)",
            "0A000",
            "set-returning functions are not allowed in FILTER",
            None,
        ),
        (
            "SELECT lag(generate_series(1, 2)) OVER ()",
            "0A000",
            "window function calls cannot contain set-returning function calls",
            hint,
        ),
        (
            "SELECT row_number() OVER (ROWS generate_series(1, 2) PRECEDING)",
            "0A000",
            "set-returning functions are not allowed in window definitions",
            None,
        ),
        (
            "SELECT NOT (generate_series(0, 1)::boolean)",
            "42804",
            "argument of NOT must not return a set",
            None,
        ),
        (
            "SELECT generate_series(1, 2) BETWEEN SYMMETRIC 1 AND 2",
            "42804",
            "argument of AND must not return a set",
            None,
        ),
        (
            "SELECT (generate_series(1, 2), 1) = (1, 1)",
            "42804",
            "row comparison operator must not return a set",
            None,
        ),
        (
            "SELECT 1 WHERE generate_series(1, 2) > 0",
            "0A000",
            "set-returning functions are not allowed in WHERE",
            None,
        ),
        (
            "SELECT 1 OFFSET generate_series(1, 2) LIMIT generate_series(1, 2)",
            "0A000",
            "set-returning functions are not allowed in OFFSET",
            None,
        ),
    ] {
        let error = validate(sql).expect_err(sql);
        assert_eq!(error.sqlstate(), Some(sqlstate), "{sql}");
        assert_eq!(error.to_string(), message, "{sql}");
        assert_eq!(error.hint(), expected_hint, "{sql}");
    }
}

#[test]
fn execution_validation_processes_window_keys_like_a_target_list() {
    for sql in [
        "SELECT row_number() OVER (PARTITION BY generate_series(1, 2) ORDER BY generate_series(1, 3))",
        "SELECT NOT (row_number() OVER (PARTITION BY generate_series(1, 2)) > 1)",
    ] {
        validate(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
}

#[test]
fn generated_distinct_booleans_accept_set_returning_comparisons() {
    for sql in [
        "SELECT generate_series(1,2) IS NOT DISTINCT FROM 1",
        "SELECT ROW(generate_series(1,2), 1) IS DISTINCT FROM ROW(1, 1)",
        "SELECT ROW(generate_series(1,2), 1) IS NOT DISTINCT FROM ROW(1, 1)",
    ] {
        validate(sql).unwrap_or_else(|error| panic!("{sql}: {error}"));
    }
    let error = validate("SELECT NOT (generate_series(1,2) IS DISTINCT FROM 1)").unwrap_err();
    assert_eq!(error.sqlstate(), Some("42804"));
}

#[test]
fn nested_set_rewrite_keeps_owned_subtrees_and_assigns_levels_by_parentage() {
    use crate::ScalarExpr;

    let schema = RowSchema::default();
    let relation = crate::ast::InternalRelationId::allocate();
    for depth in [8, 64] {
        let text = "wide_scoped_column".repeat(256);
        let original = text.as_ptr();
        let mut expression = ScalarExpr::Column(text.into());
        for _ in 0..depth {
            expression = ScalarExpr::UnaryMinus(Box::new(expression));
        }
        let mut rewritten = None;
        let mut calls = Vec::new();
        let allocations = allocation_counter::measure(|| {
            rewritten = Some(
                super::rewrite_set_calls(
                    &NoRoutines,
                    &NoRoutines,
                    expression,
                    &mut calls,
                    relation,
                    &schema,
                    &[],
                )
                .unwrap(),
            );
        });
        assert_eq!(allocations.count_total, 0, "depth {depth}: {allocations:?}");
        assert!(calls.is_empty());
        let mut leaf = rewritten.as_ref().unwrap();
        for _ in 0..depth {
            let ScalarExpr::UnaryMinus(child) = leaf else {
                panic!("unary input")
            };
            leaf = child;
        }
        assert!(matches!(leaf, ScalarExpr::Column(name) if name.as_ptr() == original));
    }

    let mut calls = Vec::new();
    let expression =
        block("SELECT generate_series(1, generate_series(1, 2)) + generate_series(3, 4)")
            .projections
            .remove(0)
            .expr;
    let result = super::rewrite_set_calls(
        &NoRoutines,
        &NoRoutines,
        expression,
        &mut calls,
        relation,
        &schema,
        &[],
    )
    .unwrap();
    assert_eq!(
        calls.iter().map(|call| call.level).collect::<Vec<_>>(),
        [0, 1, 0]
    );
    assert_eq!(
        calls[1].args[1],
        ScalarExpr::InternalColumn(relation.column(0))
    );
    assert!(matches!(result, ScalarExpr::Binary { lhs, rhs, .. }
        if *lhs == ScalarExpr::InternalColumn(relation.column(1)) && *rhs == ScalarExpr::InternalColumn(relation.column(2))));
}

#[test]
fn extracted_set_calls_retain_independent_arguments_after_their_parent_is_dropped() {
    use super::rewrite::OwnedSetProjectionPlan;
    use crate::{plan::ProjectionTarget, ScalarExpr};
    use uqa_core::{
        memory::{MemoryBudget, ProductionControl},
        CancellationToken, Value,
    };

    let memory = MemoryBudget::new(32 << 20);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&memory, &original, &invoking);
    let mut expression = block("SELECT unnest(ARRAY['seed'::text])")
        .projections
        .remove(0)
        .expr;
    expression.visit_mut(&mut |node| {
        if matches!(node, ScalarExpr::Literal(Value::Str(value)) if value == "seed") {
            *node = ScalarExpr::Literal(Value::Str("x".repeat(4 << 20)));
        }
    });
    let build = || {
        let input = std::iter::once_with(|| {
            let target = control.finish(
                ProjectionTarget::Internal(crate::ast::InternalRelationId::allocate().column(0)),
                control.empty_reservation(),
            )?;
            Ok((target, expression.copy_for_rewrite(&control)?))
        });
        OwnedSetProjectionPlan::new(
            &NoRoutines,
            &NoRoutines,
            input,
            &RowSchema::default(),
            &[],
            &control,
        )
    };
    let occupied = memory.reserve(memory.available() - (64 << 10)).unwrap();
    let mut rejected = None;
    let allocations = allocation_counter::measure(|| rejected = Some(build()));
    assert_eq!(rejected.unwrap().err().unwrap().sqlstate(), Some("53200"));
    assert!(allocations.bytes_total < 256 << 10, "{allocations:?}");
    assert_eq!(memory.used(), occupied.bytes());
    drop(occupied);
    let plan = build().unwrap();
    drop(plan.projections);
    let (mut calls, slots) = plan.calls.into_parts();
    assert_eq!(calls.len(), 1);
    let call = calls.pop().unwrap().finish(&control).unwrap();
    drop(calls);
    drop(slots);
    assert_eq!(call.level, 0);
    assert!(call.reserved_bytes() >= 4 << 20);
    assert_eq!(memory.used(), call.reserved_bytes());
    drop(call);
    assert_eq!(memory.used(), 0);
    for token in [&original, &invoking] {
        token.cancel();
        assert_eq!(build().err().unwrap().sqlstate(), Some("57014"));
        assert_eq!(memory.used(), 0);
        token.reset();
    }
}
