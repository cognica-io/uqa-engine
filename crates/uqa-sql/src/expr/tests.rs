//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::casting::cast_integer;
use super::json::value_to_json;
use super::*;
use crate::ast::Expr;

mod collations;
mod type_observation;

#[test]
fn boolean_conditions_observe_retained_fields_and_preserve_short_circuit_errors() {
    let expression = |source: &str| {
        let crate::Statement::Select(mut query) = crate::compile(&format!("SELECT {source}"))
            .unwrap()
            .remove(0)
        else {
            panic!("SELECT expression");
        };
        query.projections.remove(0).expr
    };
    for flag in [false, true] {
        let row = crate::ResultRow::from([(
            "flag".into(),
            Value::Datum(uqa_core::DatumValue::new(16, 0, vec![u8::from(flag)])),
        )]);
        for (sql, expected) in [
            ("flag", flag),
            ("NOT flag", !flag),
            ("flag AND true", flag),
            ("flag OR false", flag),
            ("CASE WHEN flag THEN true ELSE false END", flag),
        ] {
            let value = eval(&expression(sql), &EvalContext::new(Some(&row), &[])).unwrap();
            assert_eq!(truthy(&value).unwrap(), expected, "{sql}");
        }
    }
    let row = crate::ResultRow::from([(
        "flag".into(),
        Value::Datum(uqa_core::DatumValue::new(16, 0, Vec::new())),
    )]);
    for sql in [
        "flag",
        "NOT flag",
        "flag AND true",
        "flag OR false",
        "CASE WHEN flag THEN true ELSE false END",
    ] {
        let error = eval(&expression(sql), &EvalContext::new(Some(&row), &[]))
            .and_then(|value| truthy(&value))
            .unwrap_err();
        assert_eq!(error.sqlstate(), Some("XX001"), "{sql}");
    }
    for (sql, expected) in [
        ("false AND flag", false),
        ("true OR flag", true),
        ("CASE WHEN true THEN true ELSE flag END", true),
    ] {
        let value = eval(&expression(sql), &EvalContext::new(Some(&row), &[])).unwrap();
        assert_eq!(truthy(&value).unwrap(), expected, "{sql}");
    }
    assert!(!truthy(&Value::Null).unwrap());
}

/// The ordinary scalar kernels, with collation-dependent functions under the database default collation.
pub(super) fn eval_scalar_function(name: &str, args: &[Value]) -> crate::error::Result<Value> {
    super::eval_scalar_function(
        name,
        args,
        crate::catalog::collations::DEFAULT_COLLATION_OID as u32,
    )
}

struct DomainCastHook;

impl EngineHook for DomainCastHook {
    fn nextval(&self, _name: &str) -> Result<i64> {
        unreachable!("domain cast test does not call sequence functions")
    }

    fn currval(&self, _name: &str) -> Result<i64> {
        unreachable!("domain cast test does not call sequence functions")
    }

    fn setval(&self, _name: &str, _value: i64, _is_called: bool) -> Result<i64> {
        unreachable!("domain cast test does not call sequence functions")
    }

    fn resolve_type_name(&self, name: &str) -> std::result::Result<Option<ColumnType>, String> {
        let base = match name {
            "integer_domain" => ColumnType::Integer,
            "bytea_domain" => ColumnType::Bytea,
            _ => return Ok(None),
        };
        Ok(Some(ColumnType::Domain {
            collation_oid: None,
            schema: "public".into(),
            name: name.into(),
            base: Box::new(base),
            oid: 80_000,
            array_oid: None,
        }))
    }
}

#[test]
fn set_returning_built_ins_report_the_executor_diagnostic_in_scalar_evaluation() {
    let ctx = EvalContext::new(None, &[]);
    let text = |value: &str| Expr::Literal(Value::Str(value.into()));
    let call = |binding: Option<FunctionBinding>, args: Vec<Expr>| Expr::Func {
        order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
        name: "regexp_matches".into(),
        binding,
        args,
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    };
    let bound = FunctionBinding {
        object_id: None,
        builtin_oid: None,
        name: "pg_catalog.regexp_matches".into(),
        argument_types: vec!["text".into(), "text".into()],
        builtin: true,
        dispatch: None,
        invocation: None,
        value_binding: None,
        resolution_error: None,
        input_collation: None,
    };
    // A bound call is rejected before its arguments are evaluated, as the executor rejects it when it initializes the expression.
    let failing_argument = Expr::Binary {
        op: crate::ast::BinaryOp::Divide,
        lhs: Box::new(Expr::Literal(Value::Int(1))),
        rhs: Box::new(Expr::Literal(Value::Int(0))),
    };
    for expression in [
        call(Some(bound.clone()), vec![text("zz"), text("z")]),
        call(Some(bound), vec![failing_argument, text("z")]),
        call(None, vec![text("zz"), text("z")]),
    ] {
        let error = eval(&expression, &ctx).unwrap_err();
        assert_eq!(error.sqlstate(), Some("0A000"), "{expression:?}");
        assert_eq!(
            error.to_string(),
            "set-valued function called in context that cannot accept a set"
        );
    }
    let error = eval_function_call(
        "generate_series",
        vec![(None, Value::Int(1)), (None, Value::Int(2))],
        &ctx,
    )
    .unwrap_err();
    assert_eq!(error.sqlstate(), Some("0A000"));
    let error = eval_function_call(
        "regexp_matches",
        vec![
            (Some("string".into()), Value::Str("a".into())),
            (Some("pattern".into()), Value::Str("a".into())),
        ],
        &ctx,
    )
    .unwrap_err();
    assert_eq!(error.sqlstate(), Some("0A000"));
}

#[test]
fn literal_passthrough() {
    let ctx = EvalContext::new(None, &[]);
    let got = eval(&Expr::Literal(Value::Int(42)), &ctx).unwrap();
    assert_eq!(got, Value::Int(42));
}

#[test]
fn variadic_argument_helpers_preserve_names_and_evaluate_marker_values() {
    let binding = FunctionBinding::dispatched(FunctionDispatch::NamedArgument);
    let named = Expr::Func {
        order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
        name: binding.name.to_string().into(),
        binding: Some(binding),
        args: vec![
            Expr::Literal(Value::Str("items".into())),
            Expr::Literal(Value::Int(42)),
        ],
        distinct: false,
        order_by: Vec::new(),
        filter: None,
    };
    let named_variadic = wrap_variadic_argument(named);
    let Expr::Func { binding, args, .. } = &named_variadic else {
        panic!("expected named argument marker");
    };
    assert_eq!(
        binding.as_ref().and_then(|binding| binding.dispatch),
        Some(FunctionDispatch::NamedArgument)
    );
    assert!(matches!(
        &args[1],
        Expr::Func { binding, .. }
            if binding.as_ref().and_then(|binding| binding.dispatch)
                == Some(FunctionDispatch::VariadicArgument)
    ));
    assert!(matches!(
        variadic_argument_value(&named_variadic),
        Some(Expr::Literal(Value::Int(42)))
    ));
    assert!(matches!(
        call_argument_value(&named_variadic),
        Expr::Literal(Value::Int(42))
    ));

    let positional_variadic = wrap_variadic_argument(Expr::Literal(Value::Int(7)));
    let ctx = EvalContext::new(None, &[]);
    assert_eq!(
        evaluate_call_args(&[named_variadic, positional_variadic], &ctx).unwrap(),
        vec![
            (Some("items".into()), Value::Int(42)),
            (None, Value::Int(7))
        ]
    );
}

#[test]
fn catalog_domain_cast_resolution_flattens_source_and_target_types() {
    assert_eq!(
        cast_value_with_type_resolution(
            &Value::Int(-1),
            Some("integer_domain"),
            "bytea_domain",
            Some(&DomainCastHook),
        )
        .unwrap(),
        Value::Bytes(vec![0xff; 4])
    );
}

#[test]
fn md5_hashes_text_utf8_and_raw_bytea_payloads() {
    assert_eq!(
        eval_scalar_function("md5", &[Value::Str("abc".into())]).unwrap(),
        Value::Str("900150983cd24fb0d6963f7d28e17f72".into())
    );
    assert_eq!(
        eval_scalar_function("md5", &[Value::Bytes(vec![0x00, 0xff, 0x10])]).unwrap(),
        Value::Str("481e4551ec039aada760901cf52b1917".into())
    );
}

#[test]
fn length_functions_measure_declared_string_and_binary_payloads() {
    for (name, value, expected) in [
        ("length", Value::Str("é".into()), 1),
        ("length", Value::FixedChar("a  ".into()), 1),
        ("length", Value::Bytes(vec![0x00, 0xff, 0x10]), 3),
        ("char_length", Value::FixedChar("a  ".into()), 1),
        ("character_length", Value::Str("é".into()), 1),
        ("octet_length", Value::Str("é".into()), 2),
        ("octet_length", Value::FixedChar("a  ".into()), 3),
        ("octet_length", Value::Bytes(vec![0x00, 0xff, 0x10]), 3),
        ("bit_length", Value::Str("é".into()), 16),
        ("bit_length", Value::FixedChar("a  ".into()), 8),
        ("bit_length", Value::Bytes(vec![0x00, 0xff, 0x10]), 24),
    ] {
        assert_eq!(
            eval_scalar_function(name, &[value]).unwrap(),
            Value::Int(expected),
            "{name}"
        );
    }
    assert!(eval_scalar_function("char_length", &[Value::Bytes(vec![0])]).is_err());
    assert!(eval_scalar_function("length", &[Value::Int(1)]).is_err());
}

#[test]
fn param_scalar_returns_value() {
    let params = vec![SQLParam::Scalar(Value::Str("hi".into()))];
    let ctx = EvalContext::new(None, &params);
    let got = eval(&Expr::Param(1), &ctx).unwrap();
    assert_eq!(got, Value::Str("hi".into()));
}

#[test]
fn typed_param_scalar_evaluates_the_same_value_carrier() {
    let params = vec![SQLParam::typed_scalar(
        Value::Int(7),
        ColumnType::SmallInteger,
    )];
    let ctx = EvalContext::new(None, &params);
    assert_eq!(eval(&Expr::Param(1), &ctx).unwrap(), Value::Int(7));
    assert_eq!(
        eval(
            &Expr::Binary {
                op: BinaryOp::Equal,
                lhs: Box::new(Expr::Param(1)),
                rhs: Box::new(Expr::Literal(Value::Int(7))),
            },
            &ctx,
        )
        .unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn parameter_zero_is_not_aliased_to_parameter_one() {
    let params = vec![SQLParam::Scalar(Value::Str("secret".into()))];
    let ctx = EvalContext::new(None, &params);
    assert!(matches!(
        eval(&Expr::Param(0), &ctx),
        Err(SQLError::MissingParam(0))
    ));
}

#[test]
fn array_constructor_creates_a_sql_array() {
    let ctx = EvalContext::new(None, &[]);
    let got = eval(
        &Expr::Array(vec![
            Expr::Literal(Value::Int(1)),
            Expr::Literal(Value::Int(2)),
        ]),
        &ctx,
    )
    .unwrap();
    assert_eq!(
        got,
        Value::Array(ArrayValue::try_new(vec![Value::Int(1), Value::Int(2)]).unwrap())
    );
}

#[test]
fn postgres_array_literals_preserve_nesting_quotes_and_nulls() {
    assert_eq!(
        parse_pg_array_literal(r#"{{"a,b",NULL},{"c\"d","NULL"}}"#).unwrap(),
        ArrayValue::try_new(vec![
            Value::List(vec![Value::Str("a,b".into()), Value::Null]),
            Value::List(vec![Value::Str("c\"d".into()), Value::Str("NULL".into()),]),
        ])
        .unwrap()
    );
}

#[test]
fn postgres_array_literals_reject_invalid_or_ragged_shapes() {
    for literal in ["{1,}", "{1", "{{1,2},{3}}", "{{1},2}", "{\"unterminated}"] {
        let error = parse_pg_array_literal(literal).unwrap_err();
        assert!(error.to_string().contains("malformed array literal"));
    }
}

#[test]
fn multidimensional_array_functions_use_every_dimension() {
    let matrix = Value::Array(
        ArrayValue::try_new(vec![
            Value::List(vec![Value::Int(1), Value::Int(2)]),
            Value::List(vec![Value::Int(3), Value::Int(4)]),
        ])
        .unwrap(),
    );
    assert_eq!(
        eval_scalar_function("array_length", &[matrix.clone(), Value::Int(1)]).unwrap(),
        Value::Int(2)
    );
    assert_eq!(
        eval_scalar_function("array_upper", &[matrix.clone(), Value::Int(2)]).unwrap(),
        Value::Int(2)
    );
    assert_eq!(
        eval_scalar_function("array_lower", &[matrix.clone(), Value::Int(2)]).unwrap(),
        Value::Int(1)
    );
    assert_eq!(
        eval_scalar_function("cardinality", &[matrix]).unwrap(),
        Value::Int(4)
    );
    assert_eq!(
        eval_scalar_function(
            "cardinality",
            &[Value::Array(ArrayValue::try_new(Vec::new()).unwrap())]
        )
        .unwrap(),
        Value::Int(0)
    );
}

#[test]
fn array_functions_reject_ragged_values_and_invalid_arity() {
    assert!(ArrayValue::try_new(vec![
        Value::List(vec![Value::Int(1)]),
        Value::List(vec![Value::Int(2), Value::Int(3)]),
    ])
    .is_none());
    assert!(eval_scalar_function("cardinality", &[]).is_err());
    assert!(eval_scalar_function("unnest", &[]).is_err());
}

#[test]
fn projected_row_lookup_evaluates_columns_without_a_result_map() {
    struct ProjectedRow {
        names: [&'static str; 2],
        values: [Value; 2],
    }

    impl RowLookup for ProjectedRow {
        fn column(&self, name: &str) -> Option<&Value> {
            self.names
                .iter()
                .position(|candidate| *candidate == name)
                .and_then(|index| self.values.get(index))
        }

        fn qualified_column(&self, _qualifier: &str, column: &str) -> Option<&Value> {
            self.column(column)
        }
    }

    let row = ProjectedRow {
        names: ["quantity", "status"],
        values: [Value::Int(7), Value::Str("O".into())],
    };
    let ctx = EvalContext::from_row_lookup(&row, &[]);

    assert_eq!(
        eval(&Expr::Column("quantity".into()), &ctx).unwrap(),
        Value::Int(7)
    );
    assert_eq!(
        eval(
            &Expr::QualifiedColumn {
                qualifier: "lineitem".into(),
                column: "status".into(),
            },
            &ctx,
        )
        .unwrap(),
        Value::Str("O".into())
    );
    assert_eq!(
        eval(
            &Expr::Binary {
                op: BinaryOp::Greater,
                lhs: Box::new(Expr::Column("quantity".into())),
                rhs: Box::new(Expr::Literal(Value::Int(5))),
            },
            &ctx,
        )
        .unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn named_result_rows_never_infer_qualified_identity_from_dotted_labels() {
    let row = ResultRow::from([("source.id".into(), Value::Int(7))]);
    assert_eq!(row.column("source.id"), Some(&Value::Int(7)));
    assert_eq!(row.column("id"), None);
    assert_eq!(row.qualified_column("source", "id"), None);
}

#[test]
fn value_to_vector_accepts_floats_and_ints() {
    let v = Value::List(vec![Value::Float(0.5), Value::Int(1), Value::Float(-1.5)]);
    let got = value_to_vector(&v).unwrap();
    assert_eq!(got, vec![0.5, 1.0, -1.5]);
}

#[test]
fn value_to_tensor_accepts_array_of_vectors() {
    let v = Value::List(vec![
        Value::List(vec![Value::Float(1.0), Value::Int(0)]),
        Value::List(vec![Value::Int(0), Value::Float(1.0)]),
    ]);
    let got = value_to_tensor(&v).unwrap();
    assert_eq!(got, vec![vec![1.0, 0.0], vec![0.0, 1.0]]);
}

#[test]
fn value_to_vector_rejects_non_finite_and_out_of_range_elements() {
    for value in [f64::NAN, f64::INFINITY, f64::MAX] {
        assert!(value_to_vector(&Value::List(vec![Value::Float(value)])).is_err());
    }
}

#[test]
fn json_conversion_preserves_non_finite_float_meaning() {
    assert_eq!(
        value_to_json(&Value::Float(f64::NAN)),
        serde_json::Value::String("NaN".into())
    );
    assert_eq!(
        value_to_json(&Value::Float(f64::INFINITY)),
        serde_json::Value::String("Infinity".into())
    );
    assert_eq!(
        value_to_json(&Value::Float(f64::NEG_INFINITY)),
        serde_json::Value::String("-Infinity".into())
    );
}

#[test]
fn integer_projection_rejects_float_saturation_boundaries() {
    for value in [
        f64::NAN,
        f64::INFINITY,
        f64::NEG_INFINITY,
        9_223_372_036_854_775_808.0,
    ] {
        assert!(to_i64(&Value::Float(value)).is_err(), "accepted {value}");
        assert!(cast_integer(
            &Value::Float(value),
            IntegerWidth::BigInt,
            &uqa_core::memory::ProductionControl::uncontrolled()
        )
        .is_err());
    }
    assert_eq!(
        to_i64(&Value::Float(-9_223_372_036_854_775_808.0)).unwrap(),
        i64::MIN
    );
}

#[test]
fn numeric_comparison_uses_postgresql_float_promotion_and_nan_ordering() {
    // PostgreSQL 18.4 selects float8 equality, rounding this bigint before comparison.
    let rounded = Value::Float(9_007_199_254_740_992.0);
    let next_integer = Value::Int(9_007_199_254_740_993);
    assert_eq!(
        eval_comparison_op(BinaryOp::Equal, &rounded, &next_integer).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        eval_comparison_op(BinaryOp::Less, &rounded, &next_integer).unwrap(),
        Value::Bool(false)
    );

    let nan = Value::Float(f64::NAN);
    assert_eq!(
        eval_comparison_op(BinaryOp::Equal, &nan, &Value::Float(f64::NAN)).unwrap(),
        Value::Bool(true)
    );
    assert_eq!(
        eval_comparison_op(BinaryOp::Greater, &nan, &Value::Float(f64::INFINITY)).unwrap(),
        Value::Bool(true)
    );
}

#[test]
fn integer_builtins_report_overflow_instead_of_panicking_or_saturating() {
    assert!(eval_scalar_function("abs", &[Value::Int(i64::MIN)]).is_err());
    assert_eq!(
        eval_scalar_function("mod", &[Value::Int(i64::MIN), Value::Int(-1)]).unwrap(),
        Value::Int(0)
    );
    assert_eq!(
        eval_scalar_function("div", &[Value::Int(i64::MIN), Value::Int(-1)]).unwrap(),
        Value::Decimal(uqa_core::DecimalValue::parse("9223372036854775808").unwrap())
    );
    assert!(eval_scalar_function("gcd", &[Value::Int(i64::MIN), Value::Int(0)]).is_err());
    assert!(eval_scalar_function("lcm", &[Value::Int(i64::MAX), Value::Int(2)]).is_err());
    assert!(eval_scalar_function("chr", &[Value::Int(-1)]).is_err());
}

#[test]
fn temporal_builtins_distinguish_overflow_from_infinite_operands() {
    assert!(eval_scalar_function("to_timestamp", &[Value::Float(f64::MAX)]).is_err());
    assert!(eval_scalar_function(
        "make_timestamp",
        &[
            Value::Int(i64::MAX),
            Value::Int(1),
            Value::Int(1),
            Value::Int(0),
            Value::Int(0),
            Value::Int(0),
        ],
    )
    .is_err());
    assert!(eval_scalar_function(
        "make_timestamp",
        &[
            Value::Int(2026),
            Value::Int(1),
            Value::Int(1),
            Value::Int(0),
            Value::Int(0),
            Value::Float(f64::NAN),
        ],
    )
    .is_err());
    assert!(
        eval_scalar_function("make_interval", &[Value::Int(i64::MAX), Value::Int(0)],).is_err()
    );
    assert!(eval_scalar_function(
        "justify_hours",
        &[Value::Temporal(TemporalValue::Interval {
            months: 0,
            days: i32::MAX,
            micros: 86_400_000_000,
        })],
    )
    .is_err());
    assert_eq!(
        eval_binary_values(
            BinaryOp::Multiply,
            &Value::Temporal(TemporalValue::Interval {
                months: 1,
                days: 0,
                micros: 0,
            }),
            &Value::Float(f64::INFINITY),
        )
        .unwrap(),
        Value::Temporal(uqa_core::TemporalInfinity::Positive.interval())
    );
}

#[test]
fn collection_and_string_sizes_fail_without_wrapping_or_panicking() {
    assert!(
        eval_scalar_function("lpad", &[Value::Str("x".into()), Value::Int(i64::MAX)],).is_err()
    );
    assert!(
        eval_scalar_function("repeat", &[Value::Str("x".into()), Value::Int(i64::MAX)],).is_err()
    );
    assert!(eval_scalar_function(
        "array_fill",
        &[
            Value::Int(1),
            Value::Array(ArrayValue::try_new(vec![Value::Int(i64::MAX)]).unwrap()),
        ],
    )
    .is_err());

    let values = Value::Array(ArrayValue::try_new(vec![Value::Int(1), Value::Int(2)]).unwrap());
    assert!(eval_scalar_function("trim_array", &[values.clone(), Value::Int(i64::MAX)]).is_err());
    assert!(eval_scalar_function("array_sample", &[values.clone(), Value::Int(i64::MAX)]).is_err());
    let context = EvalContext::new(None, &[]);
    assert_eq!(
        eval_bound_builtin_function_call(
            &FunctionBinding::dispatched(FunctionDispatch::Subscript),
            vec![(None, values.clone()), (None, Value::Int(i64::MAX))],
            &context,
        )
        .unwrap(),
        Value::Null
    );
    assert_eq!(
        eval_bound_builtin_function_call(
            &FunctionBinding::dispatched(FunctionDispatch::Slice),
            vec![
                (None, values),
                (None, Value::Int(i64::MAX)),
                (None, Value::Int(i64::MAX)),
            ],
            &context,
        )
        .unwrap(),
        Value::Array(ArrayValue::try_new(Vec::new()).unwrap())
    );
    assert_eq!(
        eval_scalar_function(
            "overlay",
            &[
                Value::Str("abc".into()),
                Value::Str("x".into()),
                Value::Int(i64::MAX),
                Value::Int(i64::MAX),
            ],
        )
        .unwrap_err()
        .sqlstate(),
        Some("22003")
    );
}

#[test]
fn builtin_strictness_matches_null_call_semantics() {
    assert_eq!(builtin_scalar_function_strictness("abs", 1), Some(true));
    assert_eq!(
        builtin_scalar_function_strictness("pg_catalog.upper", 1),
        Some(true)
    );
    assert_eq!(
        builtin_scalar_function_strictness("coalesce", 2),
        Some(false)
    );
    assert_eq!(
        builtin_scalar_function_strictness("array_to_string", 2),
        Some(true)
    );
    assert_eq!(
        builtin_scalar_function_strictness("array_to_string", 3),
        Some(false)
    );
    assert_eq!(
        builtin_scalar_function_strictness("application_fn", 1),
        None
    );
    assert_eq!(builtin_scalar_function_strictness("to_bin", 1), Some(true));
    assert_eq!(builtin_scalar_function_strictness("to_oct", 1), Some(true));
    assert_eq!(
        bound_scalar_function_strictness(
            "BETWEEN SYMMETRIC",
            Some(&FunctionBinding::dispatched(
                FunctionDispatch::BetweenSymmetric
            )),
            3,
        ),
        Some(true)
    );
    assert_eq!(
        bound_scalar_function_strictness(
            "IS DISTINCT FROM",
            Some(&FunctionBinding::dispatched(FunctionDispatch::IsDistinct)),
            2,
        ),
        Some(false)
    );
    assert_eq!(
        eval_scalar_function("abs", &[Value::Null]).unwrap(),
        Value::Null
    );
    assert_eq!(
        eval_scalar_function("to_json", &[Value::Null]).unwrap(),
        Value::Null
    );
}

#[test]
fn standalone_search_path_keeps_the_default_and_strict_null_result() {
    let context = EvalContext::new(None, &[]);
    assert_eq!(
        eval_function_call("current_schema", Vec::new(), &context).unwrap(),
        Value::Str("public".into())
    );
    assert_eq!(
        eval_function_call(
            "pg_catalog.current_schemas",
            vec![(None, Value::Null)],
            &context
        )
        .unwrap(),
        Value::Null
    );
    let path =
        eval_function_call("current_schemas", vec![(None, Value::Bool(true))], &context).unwrap();
    assert_eq!(
        path,
        Value::Array(
            uqa_core::ArrayValue::try_new(vec![
                Value::Str("pg_catalog".into()),
                Value::Str("public".into())
            ])
            .unwrap()
        )
    );
}
