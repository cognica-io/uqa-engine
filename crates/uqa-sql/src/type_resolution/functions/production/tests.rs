//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use uqa_core::{memory::MemoryBudget, CancellationToken};

fn resolve(
    name: &str,
    binding: Option<&FunctionBinding>,
    args: &[ScalarExpr],
    column: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let mut infer = |expression: &ScalarExpr| match expression {
        ScalarExpr::Column(_) => copy(Some(column), control),
        ScalarExpr::Literal(value) => {
            super::super::super::common::value_type_with_control(value, control)
        }
        _ => Ok(None),
    };
    builtin_function_type_with_control(
        FunctionTypeCall {
            name,
            binding,
            args,
        },
        &[],
        &[],
        None,
        &mut infer,
        control,
    )
}

fn domain() -> ColumnType {
    ColumnType::Domain {
        collation_oid: None,
        schema: "app".into(),
        name: "bounded_text".into(),
        oid: 99_999,
        array_oid: None,
        base: Box::new(ColumnType::Varchar(Some(17))),
    }
}

#[test]
fn function_results_retain_nested_type_payloads_and_release_inference_scratch() {
    let budget = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let field = ScalarExpr::Column("value".into());
    let array_type = ColumnType::Array(Box::new(domain()));
    for (name, argument_count, ty, expected) in [
        ("min", 1, domain(), ColumnType::Text),
        ("array_agg", 1, domain(), array_type.clone()),
        ("array_cat", 2, array_type.clone(), array_type.clone()),
        ("unnest", 1, array_type, domain()),
        (
            "abs",
            1,
            ColumnType::Domain {
                collation_oid: None,
                schema: "app".into(),
                name: "bounded_integer".into(),
                oid: 99_998,
                array_oid: None,
                base: Box::new(ColumnType::Integer),
            },
            ColumnType::Integer,
        ),
        (
            "PG_CATALOG.ARRAY_REVERSE",
            1,
            ColumnType::Array(Box::new(ColumnType::JSON)),
            ColumnType::Array(Box::new(ColumnType::JSON)),
        ),
    ] {
        let args = vec![field.clone(); argument_count];
        let output = resolve(name, None, &args, &ty, &control).unwrap().unwrap();
        assert_eq!(*output, expected, "{name}");
        assert_eq!(budget.used(), output.reserved_bytes());
        drop(output);
        assert_eq!(budget.used(), 0);
    }
    let error = resolve(
        "abs",
        None,
        std::slice::from_ref(&field),
        &domain(),
        &control,
    )
    .unwrap_err();
    assert_eq!(error.sqlstate(), Some("42883"));
    assert_eq!(budget.used(), 0);
}

#[test]
fn function_type_dispatch_preserves_unknown_common_types_fixed_overloads_and_binding_errors() {
    let budget = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    for (name, args, expected) in [
        (
            "coalesce",
            vec![
                ScalarExpr::Literal(Value::Str("3".into())),
                ScalarExpr::Literal(Value::Int(4)),
            ],
            ColumnType::Integer,
        ),
        (
            "length",
            vec![ScalarExpr::Literal(Value::Str("text".into()))],
            ColumnType::Integer,
        ),
        (
            "array_positions",
            vec![
                ScalarExpr::Literal(Value::Null),
                ScalarExpr::Literal(Value::Null),
            ],
            ColumnType::Array(Box::new(ColumnType::Integer)),
        ),
        (
            "concat_op",
            vec![
                ScalarExpr::Literal(Value::Null),
                ScalarExpr::Literal(Value::Null),
            ],
            ColumnType::Text,
        ),
    ] {
        let output = resolve(name, None, &args, &ColumnType::Integer, &control)
            .unwrap()
            .unwrap();
        assert_eq!(*output, expected);
        assert_eq!(budget.used(), output.reserved_bytes());
        drop(output);
        assert_eq!(budget.used(), 0);
    }
    let binding = FunctionBinding {
        object_id: Some([1; 16]),
        builtin_oid: None,
        name: "app.array_sort".into(),
        argument_types: Vec::new(),
        builtin: false,
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    };
    let args = [ScalarExpr::Literal(Value::Null)];
    // A retained user procedure owns its result. The built-in resolver
    // must leave it to the procedure catalog even when the names coincide.
    assert!(resolve(
        "array_sort",
        Some(&binding),
        &args,
        &ColumnType::Integer,
        &control
    )
    .unwrap()
    .is_none());
    assert!(super::super::builtin_function_type_inner(
        "array_sort",
        Some(&binding),
        &args,
        &[],
        &crate::RowSchema::default(),
        &[],
        None
    )
    .unwrap()
    .is_none());
    assert_eq!(budget.used(), 0);
    let error = resolve("array_sort", None, &args, &ColumnType::Integer, &control).unwrap_err();
    assert_eq!(error.sqlstate(), Some("42804"));
    assert_eq!(budget.used(), 0);
    let ordinary = super::super::builtin_function_type_inner(
        "array_sort",
        None,
        &args,
        &[],
        &crate::RowSchema::default(),
        &[],
        None,
    )
    .unwrap_err();
    assert_eq!(ordinary.sqlstate(), error.sqlstate());
    assert_eq!(ordinary.to_string(), error.to_string());
}

#[test]
fn inference_resource_errors_remain_typed_and_release_partial_type_buffers() {
    let budget = MemoryBudget::new(4096);
    let original = CancellationToken::new();
    let invoking = CancellationToken::new();
    let control = ProductionControl::new(&budget, &original, &invoking);
    let field = ScalarExpr::Column("value".into());
    let oversized = ColumnType::Named("x".repeat(8192));
    let error = resolve(
        "min",
        None,
        std::slice::from_ref(&field),
        &oversized,
        &control,
    )
    .unwrap_err();
    assert_eq!(error.sqlstate(), Some("53200"));
    assert_eq!(budget.used(), 0);
    for sqlstate in ["42883", "53200", "57014"] {
        let mut infer = |_: &ScalarExpr| {
            Err(SQLError::Routine {
                sqlstate: sqlstate.into(),
                message: "fixture type failure".into(),
            })
        };
        let error = builtin_function_type_with_control(
            FunctionTypeCall {
                name: "min",
                binding: None,
                args: std::slice::from_ref(&field),
            },
            &[],
            &[],
            None,
            &mut infer,
            &control,
        )
        .unwrap_err();
        assert_eq!(error.sqlstate(), Some(sqlstate));
        assert_eq!(budget.used(), 0);
    }
    for original_cancelled in [false, true] {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        if original_cancelled {
            original.cancel();
        } else {
            invoking.cancel();
        }
        let control = ProductionControl::new(&budget, &original, &invoking);
        let error = resolve(
            "min",
            None,
            std::slice::from_ref(&field),
            &ColumnType::Integer,
            &control,
        )
        .unwrap_err();
        assert_eq!(error.sqlstate(), Some("57014"));
        assert_eq!(budget.used(), 0);
    }
}

struct Resolver {
    calls: std::sync::Mutex<Vec<String>>,
    expected_parameter: Option<ColumnType>,
}

impl FunctionTypeResolver for Resolver {
    fn has_untyped_function(&self, name: &str) -> bool {
        self.calls.lock().unwrap().push(format!("lookup:{name}"));
        false
    }

    fn resolve_function_type(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        names: &[Option<String>],
        types: &[Option<ColumnType>],
        explicit: bool,
    ) -> Result<Option<ColumnType>, SQLError> {
        self.calls.lock().unwrap().push(format!("return:{name}"));
        assert!(binding.is_none());
        assert_eq!(names, &[None]);
        assert_eq!(types, std::slice::from_ref(&self.expected_parameter));
        assert!(!explicit);
        Ok(Some(ColumnType::Array(Box::new(ColumnType::Text))))
    }
}

#[test]
fn ordinary_external_resolution_preserves_callback_order_and_typed_parameter_identity() {
    for (parameter, expected_parameter) in [
        (SQLParam::Scalar(Value::Str("x".into())), None),
        (
            SQLParam::typed_scalar(Value::Str("x".into()), ColumnType::Text),
            Some(ColumnType::Text),
        ),
    ] {
        let resolver = Resolver {
            calls: std::sync::Mutex::new(Vec::new()),
            expected_parameter,
        };
        let result = super::super::builtin_function_type_inner(
            "custom.return_values",
            None,
            &[ScalarExpr::Param(1)],
            &[],
            &crate::RowSchema::default(),
            &[parameter],
            Some(&resolver),
        )
        .unwrap();
        assert_eq!(result, Some(ColumnType::Array(Box::new(ColumnType::Text))));
        assert_eq!(
            *resolver.calls.lock().unwrap(),
            ["lookup:custom.return_values", "return:custom.return_values"]
        );
    }
}

#[test]
fn controlled_result_inference_rejects_foreign_callback_owners() {
    let budget = MemoryBudget::new(4096);
    let foreign_budget = MemoryBudget::new(4096);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let foreign = ProductionControl::new(&foreign_budget, &token, &token);
    let mut infer = |_: &ScalarExpr| copy(Some(&ColumnType::Text), &foreign);
    let args = [ScalarExpr::Literal(Value::Null)];
    let result = std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| {
        builtin_function_type_with_control(
            FunctionTypeCall {
                name: "min",
                binding: None,
                args: &args,
            },
            &[],
            &[],
            None,
            &mut infer,
            &control,
        )
    }));
    assert!(result.is_err());
    assert_eq!(budget.used(), 0);
    assert_eq!(foreign_budget.used(), 0);
}

#[test]
fn legacy_vector_compatible_array_functions_return_and_bind_true_arrays() {
    let control = ProductionControl::uncontrolled();
    for (vector, element) in [
        (ColumnType::Int2Vector, ColumnType::SmallInteger),
        (ColumnType::OidVector, ColumnType::Oid),
    ] {
        let array = ColumnType::Array(Box::new(element.clone()));
        for (name, types) in [
            (
                "array_cat",
                vec![Some(vector.clone()), Some(vector.clone())],
            ),
            (
                "array_append",
                vec![Some(vector.clone()), Some(element.clone())],
            ),
            (
                "array_prepend",
                vec![Some(element.clone()), Some(vector.clone())],
            ),
            (
                "array_remove",
                vec![Some(vector.clone()), Some(element.clone())],
            ),
            (
                "array_replace",
                vec![
                    Some(vector.clone()),
                    Some(element.clone()),
                    Some(element.clone()),
                ],
            ),
        ] {
            let family = crate::catalog::builtin_routines::CompatibleArrayCall::for_call(
                name,
                None,
                types.len(),
            )
            .unwrap();
            let result = super::super::compatible_array_result_type(family, &types, &control)
                .unwrap()
                .unwrap();
            assert_eq!(*result, array, "{name}");
            let targets = super::super::builtin_function_argument_targets(name, &types);
            assert!(!targets.iter().flatten().any(|ty| ty == &vector));
        }
        assert_eq!(
            *array_element_type(Some(&vector), &control)
                .unwrap()
                .unwrap(),
            element
        );
    }
    let family =
        crate::catalog::builtin_routines::CompatibleArrayCall::for_call("array_append", None, 2)
            .unwrap();
    let result = super::super::compatible_array_result_type(
        family,
        &[Some(ColumnType::Int2Vector), Some(ColumnType::Integer)],
        &control,
    )
    .unwrap()
    .unwrap();
    assert_eq!(*result, ColumnType::Array(Box::new(ColumnType::Integer)));
}

#[test]
fn nullif_result_follows_its_selected_equality_left_operand() {
    let budget = MemoryBudget::new(64 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let schema = crate::RowSchema::default();
    for (source, expected) in [
        ("NULLIF(1,2.0)", "numeric"),
        ("NULLIF(1::smallint,2::integer)", "smallint"),
        ("NULLIF(1::real,2::integer)", "real"),
        ("NULLIF('a'::varchar,'b'::text)", "text"),
        ("NULLIF(NULL,2)", "integer"),
        ("NULLIF(NULL,NULL)", "text"),
    ] {
        let crate::Statement::Select(mut query) = crate::compile(&format!("SELECT {source}"))
            .unwrap()
            .remove(0)
        else {
            panic!("SELECT expression");
        };
        let scalar = crate::plan::ExpressionPlan::lower(query.projections.remove(0).expr).scalar;
        let result = crate::scalar_type_with_control(&scalar, &schema, &[], &control)
            .unwrap()
            .unwrap();
        assert_eq!(result.sql_name(), expected, "{source}");
        drop(result);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn nullif_dynamic_inputs_keep_the_original_left_result_type() {
    let schema = crate::RowSchema::with_types(
        vec!["dynamic".into(), "other".into(), "declared".into()],
        vec![None, None, Some(ColumnType::Integer)],
    );
    let budget = MemoryBudget::new(64 * 1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    for (source, expected) in [
        ("NULLIF(dynamic,other)", None),
        ("NULLIF(dynamic,1)", None),
        ("NULLIF(dynamic,declared)", None),
        ("NULLIF(1,dynamic)", Some("integer")),
        ("NULLIF(declared,dynamic)", Some("integer")),
        ("NULLIF('a',dynamic)", Some("text")),
    ] {
        let crate::Statement::Select(mut query) = crate::compile(&format!("SELECT {source}"))
            .unwrap()
            .remove(0)
        else {
            panic!("SELECT expression");
        };
        let scalar = crate::plan::ExpressionPlan::lower(query.projections.remove(0).expr).scalar;
        let result = crate::scalar_type_with_control(&scalar, &schema, &[], &control).unwrap();
        assert_eq!(
            result.as_ref().map(|ty| ty.sql_name()).as_deref(),
            expected,
            "{source}"
        );
        drop(result);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn array_positions_requires_both_declared_arguments() {
    let control = ProductionControl::uncontrolled();
    let error = resolve(
        "array_positions",
        None,
        &[ScalarExpr::Literal(Value::Null)],
        &ColumnType::Integer,
        &control,
    )
    .unwrap_err();
    assert_eq!(error.sqlstate(), Some("42883"));
}
