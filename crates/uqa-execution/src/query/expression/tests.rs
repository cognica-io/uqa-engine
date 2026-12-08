//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::scalar::plan::{PhysicalOuterRow, PhysicalSubqueryRunner};
use crate::{PhysicalRow, RowSchema, SubqueryResult};
use parking_lot::Mutex;
use uqa_sql::ast::{ColumnType, FunctionBinding, FunctionDispatch, NumericOperator};
use uqa_sql::expr::EngineHook;
use uqa_sql::plan::{AggregateClassifier, QueryPlan};
use uqa_sql::ResultRow;

mod aggregate_types;

#[derive(Default)]
struct Context {
    events: Mutex<Vec<&'static str>>,
    callback: bool,
}

impl EngineHook for Context {
    fn nextval(&self, _: &str) -> Result<i64, SQLError> {
        panic!("unexpected sequence call")
    }
    fn currval(&self, _: &str) -> Result<i64, SQLError> {
        panic!("unexpected sequence call")
    }
    fn setval(&self, _: &str, _: i64, _: bool) -> Result<i64, SQLError> {
        panic!("unexpected sequence call")
    }
    fn call_bound_user_function(
        &self,
        binding: &FunctionBinding,
        arguments: &[(Option<String>, Value)],
    ) -> Option<Result<Value, SQLError>> {
        assert_eq!(binding.object_id, Some([7; 16]));
        assert_eq!(arguments, &[(None, Value::Int(0))]);
        self.events.lock().push("user");
        Some(Ok(Value::Str("user".into())))
    }
    fn call_scalar_function(
        &self,
        name: &str,
        arguments: &[Value],
    ) -> Option<Result<Value, SQLError>> {
        if self.callback && name == "pg_get_viewdef" {
            assert_eq!(arguments, &[Value::Int(0)]);
            self.events.lock().push("callback");
            Some(Ok(Value::Str("callback".into())))
        } else {
            None
        }
    }
}

impl FunctionTypeResolver for Context {
    fn resolve_collation_name(&self, _: &str) -> Result<Option<u32>, SQLError> {
        self.events.lock().push("collation");
        Err(SQLError::Routine {
            sqlstate: "42501".into(),
            message: "permission denied for schema private".into(),
        })
    }

    fn has_untyped_function(&self, name: &str) -> bool {
        self.callback && name == "pg_get_viewdef"
    }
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

#[test]
fn scoped_collation_lookup_preserves_catalog_errors() {
    let context = Arc::new(Context::default());
    let evaluator =
        ScopedExpressionEvaluator::shared(context.clone(), &[], uqa_core::CancellationToken::new());
    let uqa_sql::Statement::Select(query) =
        uqa_sql::compile("SELECT 'x'::text COLLATE private.\"C\"")
            .unwrap()
            .remove(0)
    else {
        panic!("query")
    };
    let expression = uqa_sql::plan::ExpressionPlan::lower(query.projections[0].expr.clone()).scalar;
    let error = evaluator
        .expression_type(&expression, &RowSchema::default())
        .unwrap_err();
    assert_eq!(error.sqlstate(), Some("42501"));
    assert_eq!(error.to_string(), "permission denied for schema private");
    assert_eq!(*context.events.lock(), ["collation"]);
}

impl AggregateClassifier for Context {
    fn is_registered_aggregate(&self, _: &str) -> bool {
        false
    }
}

impl crate::functions::AggregateFunctionRegistry for Context {
    fn registered_aggregate_function(
        &self,
        _: &str,
    ) -> Option<Arc<dyn crate::functions::SQLAggregateFactory>> {
        None
    }
}

impl PhysicalSubqueryRunner for Context {
    fn execute_subquery(
        &self,
        _: usize,
        _: &QueryPlan,
        _: PhysicalOuterRow<'_>,
        _: &[SQLParam],
    ) -> Result<SubqueryResult, SQLError> {
        panic!("unexpected subquery")
    }
}

impl QueryExpressionContext for Context {
    fn expression_evaluator<'a>(
        &'a self,
        _: &'a [SQLParam],
    ) -> Result<SharedExpressionEvaluator<'a>, SQLError> {
        panic!("unexpected nested evaluator")
    }
    fn subquery_plans(&self) -> &[QueryPlan] {
        &[]
    }
}

impl ScalarExpressionContext for Context {
    fn intercept_function(
        &self,
        name: &str,
        arguments: &[ScalarExpr],
        _: &dyn RowLookup,
        evaluate: &mut dyn FnMut(&ScalarExpr) -> Result<Value, SQLError>,
    ) -> Result<Option<Value>, SQLError> {
        if matches!(name, "pg_get_viewdef" | "pg_catalog.pg_get_viewdef") {
            self.events.lock().push("catalog");
            for argument in arguments {
                evaluate(argument)?;
            }
            Ok(Some(Value::Str("catalog".into())))
        } else {
            Ok(None)
        }
    }
}

fn binding(builtin: bool) -> FunctionBinding {
    FunctionBinding {
        object_id: (!builtin).then_some([7; 16]),
        builtin_oid: None,
        name: if builtin {
            "pg_catalog.pg_get_viewdef"
        } else {
            "shadow.pg_get_viewdef"
        }
        .into(),
        argument_types: vec!["oid".into()],
        builtin,
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    }
}

fn call(name: &str, binding: Option<FunctionBinding>) -> ScalarExpr {
    ScalarExpr::Func {
        order_syntax: uqa_sql::ast::FunctionOrderSyntax::Ordinary,
        name: name.into(),
        binding,
        args: vec![ScalarExpr::Literal(Value::Int(0))],
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    }
}

fn evaluate_both(context: &Arc<Context>, expression: &ScalarExpr) -> [ExecResult<Value>; 2] {
    let evaluator =
        ScopedExpressionEvaluator::shared(context.clone(), &[], uqa_core::CancellationToken::new());
    [
        evaluator.evaluate(expression, &ResultRow::new()),
        evaluator.evaluate_physical(
            expression,
            &RowSchema::default(),
            &PhysicalRow::from_values(Vec::new()),
        ),
    ]
}

#[test]
fn selected_user_routines_and_callbacks_keep_dispatch_precedence() {
    let context = Arc::new(Context::default());
    for result in evaluate_both(&context, &call("pg_get_viewdef", Some(binding(false)))) {
        assert_eq!(result.unwrap(), Value::Str("user".into()));
    }
    assert_eq!(*context.events.lock(), ["user", "user"]);
    let context = Arc::new(Context {
        callback: true,
        ..Context::default()
    });
    for result in evaluate_both(&context, &call("pg_get_viewdef", None)) {
        assert_eq!(result.unwrap(), Value::Str("callback".into()));
    }
    assert_eq!(*context.events.lock(), ["callback", "callback"]);
}

#[test]
fn catalog_interception_uses_the_bound_identity() {
    let context = Arc::new(Context {
        callback: true,
        ..Context::default()
    });
    for name in ["pg_get_viewdef", "old_display_name"] {
        for result in evaluate_both(&context, &call(name, Some(binding(true)))) {
            assert_eq!(result.unwrap(), Value::Str("catalog".into()));
        }
    }
    assert_eq!(*context.events.lock(), ["catalog"; 4]);
    let context = Arc::new(Context::default());
    for result in evaluate_both(&context, &call("pg_get_viewdef", None)) {
        assert_eq!(result.unwrap(), Value::Str("catalog".into()));
    }
    assert_eq!(*context.events.lock(), ["catalog"; 2]);
}

#[test]
fn binding_errors_and_structural_operators_bypass_name_interception() {
    let context = Arc::new(Context::default());
    let expression = call(
        "pg_get_viewdef",
        Some(FunctionBinding::undefined_function(
            "pg_get_viewdef",
            "pg_get_viewdef(boolean)",
        )),
    );
    for result in evaluate_both(&context, &expression) {
        let crate::ExecError::SQL(error) = result.unwrap_err() else {
            panic!("function binding lost its SQL error");
        };
        assert_eq!(error.sqlstate(), Some("42883"));
    }
    let expression = call(
        "pg_get_viewdef",
        Some(FunctionBinding::dispatched(
            FunctionDispatch::NumericOperator(NumericOperator::Absolute),
        )),
    );
    for result in evaluate_both(&context, &expression) {
        assert_eq!(result.unwrap(), Value::Int(0));
    }
    assert!(context.events.lock().is_empty());
}

#[test]
fn shared_and_borrowed_evaluators_admit_exact_headers_and_release_last_readers() {
    use uqa_core::{memory::MemoryBudget, CancellationToken};
    let context = Arc::new(Context::default());
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let bytes = size_of::<ScopedExpressionEvaluator<'_>>();
    for borrowed in [false, true] {
        for limit in [bytes - 1, bytes] {
            let budget = MemoryBudget::new(limit);
            let control = ProductionControl::new(&budget, &original, &invoking);
            let capture = || {
                if borrowed {
                    ScopedExpressionEvaluator::borrowed_with_control(
                        context.as_ref(),
                        &[],
                        invoking.clone(),
                        &control,
                    )
                } else {
                    ScopedExpressionEvaluator::shared_with_control(
                        context.clone(),
                        &[],
                        invoking.clone(),
                        &control,
                    )
                }
            };
            if limit < bytes {
                assert_eq!(capture().err().unwrap().sqlstate(), Some("53200"));
                assert_eq!(budget.used(), 0);
                continue;
            }
            let evaluator = capture().unwrap();
            assert_eq!(budget.used(), bytes);
            assert_eq!(
                evaluator
                    .evaluate(&ScalarExpr::Literal(Value::Int(42)), &ResultRow::new())
                    .unwrap(),
                Value::Int(42)
            );
            let reader = evaluator.clone();
            drop(evaluator);
            assert_eq!(budget.used(), bytes);
            drop(reader);
            assert_eq!(budget.used(), 0);
            for token in [&original, &invoking] {
                token.cancel();
                assert_eq!(capture().err().unwrap().sqlstate(), Some("57014"));
                assert_eq!(budget.used(), 0);
                token.reset();
            }
        }
    }
    assert_eq!(Arc::strong_count(&context), 1);
    assert!(context.events.lock().is_empty());
}
