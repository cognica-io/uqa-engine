//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::RowSchema;
use uqa_core::{memory::MemoryBudget, CancellationToken};

#[test]
fn selected_operand_types_retain_catalog_identity_and_resource_scope() {
    struct Catalog<'a> {
        ty: ColumnType,
        cancel: Option<&'a CancellationToken>,
    }
    impl crate::expr::EngineHook for Catalog<'_> {
        fn nextval(&self, _: &str) -> Result<i64, SQLError> {
            panic!("type observation must not evaluate its operand")
        }
        fn currval(&self, _: &str) -> Result<i64, SQLError> {
            unreachable!()
        }
        fn setval(&self, _: &str, _: i64, _: bool) -> Result<i64, SQLError> {
            unreachable!()
        }
        fn resolve_type_name(&self, name: &str) -> Result<Option<ColumnType>, String> {
            if let Some(cancel) = self.cancel {
                cancel.cancel();
            }
            Ok(matches!(name, "domain#20001" | "app.event_date").then(|| self.ty.clone()))
        }
    }
    let ty = ColumnType::Domain {
        schema: "app".into(),
        name: "event_date".into(),
        oid: 20_001,
        array_oid: Some(20_002),
        collation_oid: None,
        base: Box::new(ColumnType::Date),
    };
    let schema = RowSchema::with_types(vec!["d".into()], vec![Some(ty.clone())]);
    for (limit, cancellation, state) in [
        (8192, 0, None),
        (0, 0, Some("53200")),
        (8192, 1, Some("57014")),
        (8192, 2, Some("57014")),
        (8192, 3, Some("57014")),
    ] {
        let budget = MemoryBudget::new(limit);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let control = ProductionControl::new(&budget, &original, &invoking);
        match cancellation {
            1 => original.cancel(),
            2 => invoking.cancel(),
            _ => {}
        }
        let catalog = Catalog {
            ty: ty.clone(),
            cancel: (cancellation == 3).then_some(&invoking),
        };
        for expression in [
            ScalarExpr::Column("d".into()),
            ScalarExpr::Cast {
                expr: Box::new(ScalarExpr::Literal(Value::Null)),
                ty: "app.event_date".into(),
                implicit: false,
            },
            ScalarExpr::TypedLiteral {
                value: Value::Null,
                ty: "domain#20001".into(),
                bound_type: Some(ty.clone()),
                collation_oid: None,
                composite_source: None,
                parameter_index: None,
            },
        ] {
            let result = scalar_operand_type_with_engine_and_control(
                &expression,
                &schema,
                &[],
                Some(&catalog),
                &control,
            );
            if let Some(state) = state {
                assert_eq!(result.unwrap_err().sqlstate(), Some(state));
            } else {
                let result = result.unwrap().unwrap();
                assert_eq!(*result, ty);
                assert_eq!(budget.used(), result.reserved_bytes());
            }
            assert_eq!(budget.used(), 0);
        }
    }
}

#[test]
fn selected_type_observation_keeps_regtype_without_rebinding_catalog_inputs() {
    use crate::ast::{
        FunctionBinding, FunctionDispatch, FunctionOrderSyntax, FunctionResolutionError,
    };

    for ty in ["enum#20001", "app.bounded_array", "composite#20003"] {
        let binding = FunctionBinding::dispatched(FunctionDispatch::TypeOf { type_oid: 20_001 });
        let mut expression = ScalarExpr::Func {
            name: binding.name.to_string(),
            binding: Some(binding),
            args: vec![ScalarExpr::Cast {
                implicit: false,
                expr: Box::new(ScalarExpr::Literal(Value::Null)),
                ty: ty.into(),
            }],
            distinct: false,
            order_syntax: FunctionOrderSyntax::Ordinary,
            order_by: Vec::new(),
            filter: None,
        };
        let schema = RowSchema::default();
        assert_eq!(
            crate::scalar_type(&expression, &schema, &[]).unwrap(),
            Some(ColumnType::Regtype)
        );
        for cancel in [None, Some(false), Some(true)] {
            let budget = MemoryBudget::new(1024);
            let original = CancellationToken::new();
            let invoking = CancellationToken::new();
            let control = ProductionControl::new(&budget, &original, &invoking);
            if let Some(owner) = cancel {
                if owner {
                    original.cancel();
                } else {
                    invoking.cancel();
                }
            }
            let result =
                scalar_cast_source_type_name_with_control(&expression, &schema, &[], &control);
            if cancel.is_some() {
                assert_eq!(result.unwrap_err().sqlstate(), Some("57014"));
            } else {
                assert_eq!(
                    &*result.unwrap().unwrap(),
                    &ColumnType::Regtype.catalog_name()
                );
            }
            assert_eq!(budget.used(), 0);
        }
        let ScalarExpr::Func {
            binding: Some(binding),
            ..
        } = &mut expression
        else {
            unreachable!()
        };
        binding.resolution_error = Some(Box::new(FunctionResolutionError::UndefinedFunction {
            signature: "missing(integer)".into(),
        }));
        assert_eq!(
            crate::scalar_type(&expression, &schema, &[])
                .unwrap_err()
                .sqlstate(),
            Some("42883")
        );
    }
}

#[test]
fn row_field_collations_use_analyzed_inputs_and_observe_cancellation() {
    let schema = RowSchema::with_types(
        vec!["selected".into(), "indeterminate".into()],
        vec![Some(ColumnType::Text); 2],
    )
    .with_column_collations([Some(950), Some(0)]);
    let expressions = [
        (ScalarExpr::Column("selected".into()), 950),
        (ScalarExpr::Position(1), 0),
        (ScalarExpr::Literal(Value::Null), 0),
        (
            ScalarExpr::Collated {
                expr: Box::new(ScalarExpr::Literal(Value::Str("B".into()))),
                ty: ColumnType::Text,
                collation: crate::ir::ResultCollation::new(
                    crate::catalog::collations::derivation::Derivation::Explicit(963),
                    100,
                ),
            },
            963,
        ),
    ];
    for cancel in [None, Some(false), Some(true)] {
        let budget = MemoryBudget::new(4096);
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let control = ProductionControl::new(&budget, &original, &invoking);
        if let Some(owner) = cancel {
            if owner {
                original.cancel();
            } else {
                invoking.cancel();
            }
        }
        for (expression, expected) in &expressions {
            let field =
                scalar_record_field_type_with_control(expression, &schema, &[], None, &control);
            if cancel.is_some() {
                assert_eq!(field.unwrap_err().sqlstate(), Some("57014"));
            } else {
                assert_eq!(field.unwrap().unwrap().collation_oid, Some(*expected));
            }
            assert_eq!(budget.used(), 0);
        }
    }
}

fn domain(base: ColumnType) -> ColumnType {
    ColumnType::Domain {
        collation_oid: None,
        schema: "app".into(),
        name: "bounded".into(),
        oid: 91_001,
        array_oid: None,
        base: Box::new(base),
    }
}

#[test]
fn folded_row_fields_keep_their_declared_domain_oid_without_a_catalog_lookup() {
    use crate::ir::{RetainedConstantValue, RetainedScalarLiteral};

    let control = ProductionControl::uncontrolled();
    let ty = domain(ColumnType::Real);
    let name = ty.catalog_name();
    let value = control.copy_value(&Value::Null).unwrap();
    let expressions = [
        ScalarExpr::TypedLiteral {
            value: Value::Null,
            ty: name.clone(),
            bound_type: Some(ty.clone()),
            collation_oid: None,
            composite_source: None,
            parameter_index: None,
        },
        ScalarExpr::RetainedLiteral(RetainedScalarLiteral::new(
            RetainedConstantValue::from_produced(value, &control).unwrap(),
            Some(ty),
            Some(name),
            None,
        )),
    ];
    for field in expressions {
        let field = scalar_record_field_type_with_control(
            &field,
            &RowSchema::default(),
            &[],
            None,
            &control,
        )
        .unwrap()
        .unwrap();
        assert_eq!(field.oid, 91_001);
    }
}

#[test]
fn array_constructor_common_type_includes_unknown_inputs() {
    let schema = RowSchema::with_types(vec!["domain".into()], vec![Some(domain(ColumnType::Text))]);
    let known = ScalarExpr::Column("domain".into());
    let unknown = ScalarExpr::Literal(Value::Null);
    let token = CancellationToken::new();
    let budget = MemoryBudget::new(2048);
    let control = ProductionControl::new(&budget, &token, &token);
    for (items, oid) in [
        (vec![known.clone(), known.clone()], 91_001),
        (vec![known.clone(), unknown.clone()], 25),
        (vec![unknown, known], 25),
    ] {
        assert_eq!(
            scalar_array_element_oid_with_control(&items, &schema, &[], None, &control).unwrap(),
            Some(oid)
        );
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn constructor_result_inference_retains_catalog_identity_without_a_resolver() {
    let ty = ColumnType::Composite(crate::ast::CompositeTypeReference {
        schema: "app".repeat(100),
        name: "pair".repeat(100),
        oid: 20_001,
        array_oid: 20_002,
        relation_oid: 20_003,
    });
    let row = ScalarExpr::CompositeRow {
        items: vec![ScalarExpr::Literal(Value::Int(1))],
        binding: crate::ast::CompositeRowBinding {
            layout: None,
            argument_types: None,
            ty: "composite#20001".into(),
            attributes: vec![1],
        },
        bound_type: Some(ty.clone()),
    };
    let token = CancellationToken::new();
    let schema = RowSchema::default();
    let budget = MemoryBudget::new(2048);
    let control = ProductionControl::new(&budget, &token, &token);
    let inferred = crate::scalar_type_with_control(&row, &schema, &[], &control)
        .unwrap()
        .unwrap();
    assert_eq!(*inferred, ty);
    assert!(budget.used() >= 700);
    drop(inferred);
    assert_eq!(budget.used(), 0);
    let small = MemoryBudget::new(32);
    let control = ProductionControl::new(&small, &token, &token);
    assert_eq!(
        crate::scalar_type_with_control(&row, &schema, &[], &control)
            .unwrap_err()
            .sqlstate(),
        Some("53200")
    );
    assert_eq!(small.used(), 0);
    token.cancel();
    assert_eq!(
        crate::scalar_type_with_control(&row, &schema, &[], &control)
            .unwrap_err()
            .sqlstate(),
        Some("57014")
    );
}

#[test]
fn constructor_cast_sources_keep_their_catalog_identity_under_the_output_budget() {
    let budget = MemoryBudget::new(128);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let row = ScalarExpr::CompositeRow {
        bound_type: None,
        items: vec![ScalarExpr::Literal(Value::Int(1))],
        binding: crate::ast::CompositeRowBinding {
            layout: None,
            argument_types: None,
            ty: "composite#20001".into(),
            attributes: vec![1],
        },
    };
    let name =
        scalar_cast_source_type_name_with_control(&row, &RowSchema::default(), &[], &control)
            .unwrap()
            .unwrap();
    assert_eq!(&*name, "composite#20001");
    assert_eq!(budget.used(), name.reserved_bytes());
    drop(name);
    assert_eq!(budget.used(), 0);
}

#[test]
fn record_cast_names_preserve_named_sources_but_not_anonymous_nulls() {
    let composite = ColumnType::Composite(crate::ast::CompositeTypeReference {
        schema: "app".into(),
        name: "pair".into(),
        oid: 20_001,
        array_oid: 20_002,
        relation_oid: 20_003,
    });
    let domain = domain(composite.clone());
    let schema = RowSchema::with_types(
        vec!["named".into(), "domain".into()],
        vec![Some(composite.clone()), Some(domain.clone())],
    );
    let token = CancellationToken::new();
    let budget = MemoryBudget::new(8192);
    let control = ProductionControl::new(&budget, &token, &token);
    for target in ["record", "pg_catalog.record"] {
        for (source, expected_source, expected_operand) in [
            (
                ScalarExpr::Position(0),
                composite.catalog_name(),
                composite.catalog_name(),
            ),
            (
                ScalarExpr::Position(1),
                domain.catalog_name(),
                composite.catalog_name(),
            ),
            (
                ScalarExpr::Literal(Value::Null),
                target.into(),
                target.into(),
            ),
        ] {
            let expression = ScalarExpr::Cast {
                implicit: false,
                expr: Box::new(source),
                ty: target.into(),
            };
            for (preserve_domain, expected) in [(true, expected_source), (false, expected_operand)]
            {
                let name = operand_type_name(
                    &expression,
                    &schema,
                    &[],
                    OperandCatalog::live(None),
                    &control,
                    preserve_domain,
                )
                .unwrap()
                .unwrap();
                assert_eq!(&*name, &expected);
                assert_eq!(budget.used(), name.reserved_bytes());
                drop(name);
                assert_eq!(budget.used(), 0);
            }
        }
    }
    let typed_null = ScalarExpr::Cast {
        implicit: false,
        expr: Box::new(ScalarExpr::Literal(Value::Null)),
        ty: "record".into(),
    };
    assert_eq!(
        scalar_array_element_oid_with_control(
            std::slice::from_ref(&typed_null),
            &schema,
            &[],
            None,
            &control
        )
        .unwrap(),
        Some(2249)
    );
    assert_eq!(budget.used(), 0);
    token.cancel();
    assert_eq!(
        scalar_array_element_oid_with_control(&[typed_null], &schema, &[], None, &control)
            .unwrap_err()
            .sqlstate(),
        Some("57014")
    );
    assert_eq!(budget.used(), 0);
}

#[test]
fn array_constructor_type_selection_resolves_aliases_and_checks_catalog_absence() {
    struct Catalog<'a> {
        ty: ColumnType,
        token: &'a CancellationToken,
    }
    impl crate::expr::EngineHook for Catalog<'_> {
        fn nextval(&self, _: &str) -> Result<i64, SQLError> {
            unreachable!()
        }
        fn currval(&self, _: &str) -> Result<i64, SQLError> {
            unreachable!()
        }
        fn setval(&self, _: &str, _: i64, _: bool) -> Result<i64, SQLError> {
            unreachable!()
        }
        fn resolve_type_name(&self, name: &str) -> Result<Option<ColumnType>, String> {
            if matches!(name, "composite#20001" | "app.pair") {
                Ok(Some(self.ty.clone()))
            } else {
                self.token.cancel();
                Ok(None)
            }
        }
    }
    let token = CancellationToken::new();
    let budget = MemoryBudget::new(8192);
    let control = ProductionControl::new(&budget, &token, &token);
    let schema = RowSchema::default();
    let catalog = Catalog {
        ty: ColumnType::Composite(crate::ast::CompositeTypeReference {
            schema: "app".into(),
            name: "pair".into(),
            oid: 20001,
            array_oid: 20002,
            relation_oid: 20003,
        }),
        token: &token,
    };
    let items = ["composite#20001", "app.pair"].map(|ty| ScalarExpr::Cast {
        implicit: false,
        expr: Box::new(ScalarExpr::Literal(Value::Null)),
        ty: ty.into(),
    });
    assert_eq!(
        scalar_array_element_oid_with_control(&items, &schema, &[], Some(&catalog), &control)
            .unwrap(),
        Some(20001)
    );
    assert_eq!(budget.used(), 0);
    let absent = ScalarExpr::Cast {
        implicit: false,
        expr: Box::new(ScalarExpr::Literal(Value::Null)),
        ty: "absent".into(),
    };
    assert_eq!(
        scalar_array_element_oid_with_control(&[absent], &schema, &[], Some(&catalog), &control)
            .unwrap_err()
            .sqlstate(),
        Some("57014")
    );
    assert_eq!(budget.used(), 0);
}

#[test]
fn legacy_vector_cast_sources_retain_domain_identity_without_changing_operators() {
    let budget = MemoryBudget::new(65_536);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let ty = domain(ColumnType::Int2Vector);
    let schema = RowSchema::with_types(vec!["value".into()], vec![Some(ty.clone())]);
    let params = [SQLParam::typed_scalar(Value::Null, ty.clone())];
    for expression in [
        ScalarExpr::Column("value".into()),
        ScalarExpr::Position(0),
        ScalarExpr::Param(1),
        ScalarExpr::TypedLiteral {
            collation_oid: None,
            composite_source: None,
            value: Value::Null,
            ty: "ignored_spelling".into(),
            bound_type: Some(ty.clone()),
            parameter_index: None,
        },
    ] {
        let name =
            scalar_cast_source_type_name_with_control(&expression, &schema, &params, &control)
                .unwrap()
                .unwrap();
        assert_eq!(&*name, &ty.catalog_name());
        drop(name);
        let name = scalar_operand_type_name_with_control(&expression, &schema, &params, &control)
            .unwrap()
            .unwrap();
        assert_eq!(&*name, "pg_catalog.\"int2vector\"");
        drop(name);
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn operand_names_keep_bound_type_and_unknown_literal_precedence() {
    let budget = MemoryBudget::new(65_536);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let ty = domain(domain(ColumnType::Varchar(Some(12))));
    let schema = RowSchema::with_types(vec!["value".into()], vec![Some(ty.clone())]);
    for (expression, expected) in [
        (
            ScalarExpr::Column("value".into()),
            "pg_catalog.\"varchar\"(12)",
        ),
        (
            ScalarExpr::TypedLiteral {
                collation_oid: None,
                composite_source: None,
                value: Value::Int(1),
                ty: "ignored_spelling".into(),
                bound_type: Some(domain(ColumnType::SmallInteger)),
                parameter_index: None,
            },
            "pg_catalog.\"int2\"",
        ),
        (
            ScalarExpr::Cast {
                implicit: false,
                expr: Box::new(ScalarExpr::Literal(Value::Int(1))),
                ty: "pg_catalog.int8".into(),
            },
            "pg_catalog.int8",
        ),
        (
            ScalarExpr::Literal(Value::Int(i64::MAX)),
            "pg_catalog.\"int8\"",
        ),
    ] {
        let name = scalar_operand_type_name_with_control(&expression, &schema, &[], &control)
            .unwrap()
            .unwrap();
        assert_eq!(&*name, expected);
        assert_eq!(budget.used(), name.reserved_bytes());
        drop(name);
        assert_eq!(budget.used(), 0);
    }
    for expression in [
        ScalarExpr::Literal(Value::Str("unknown".into())),
        ScalarExpr::Column("missing".into()),
    ] {
        assert!(
            scalar_operand_type_name_with_control(&expression, &schema, &[], &control)
                .unwrap()
                .is_none()
        );
        assert_eq!(budget.used(), 0);
    }
    assert_eq!(schema.column_type(0), Some(&ty));
}

#[test]
fn integer_operand_widths_keep_literal_domain_and_parameter_rules() {
    let budget = MemoryBudget::new(65_536);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let schema = RowSchema::with_types(
        vec!["narrow".into()],
        vec![Some(domain(ColumnType::SmallInteger))],
    );
    let narrow = ScalarExpr::Column("narrow".into());
    let params = [SQLParam::typed_scalar(
        Value::Int(1),
        domain(ColumnType::BigInteger),
    )];
    for (right, expected) in [
        (narrow.clone(), Some(IntegerWidth::SmallInt)),
        (
            ScalarExpr::Literal(Value::Int(1)),
            Some(IntegerWidth::Integer),
        ),
        (
            ScalarExpr::Literal(Value::Int(i64::MAX)),
            Some(IntegerWidth::BigInt),
        ),
        (ScalarExpr::Param(1), Some(IntegerWidth::BigInt)),
        (
            ScalarExpr::UnaryMinus(Box::new(ScalarExpr::Binary {
                op: BinaryOp::Add,
                lhs: Box::new(ScalarExpr::Literal(Value::Int(1))),
                rhs: Box::new(ScalarExpr::Literal(Value::Int(i64::MAX))),
            })),
            Some(IntegerWidth::BigInt),
        ),
        (ScalarExpr::Literal(Value::Str("unknown".into())), None),
    ] {
        assert_eq!(
            scalar_integer_operation_width_with_control(
                &narrow, &right, &schema, &params, &control
            )
            .unwrap(),
            expected
        );
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn analyzed_integer_widths_use_the_bound_type_without_allocating_names() {
    let schema = RowSchema::default();
    let budget = MemoryBudget::new(0);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    for (ty, expected) in [
        (ColumnType::SmallInteger, IntegerWidth::SmallInt),
        (ColumnType::Integer, IntegerWidth::Integer),
        (ColumnType::BigInteger, IntegerWidth::BigInt),
        (
            domain(domain(ColumnType::SmallInteger)),
            IntegerWidth::SmallInt,
        ),
        (
            ColumnType::Named(" PG_CATALOG.INT4 ".into()),
            IntegerWidth::Integer,
        ),
    ] {
        let operand = retained_operand(ty);
        let allocations = allocation_counter::measure(|| {
            for _ in 0..10_000 {
                assert_eq!(
                    scalar_integer_operation_width_with_control(
                        &operand,
                        &operand,
                        &schema,
                        &[],
                        &control,
                    )
                    .unwrap(),
                    Some(expected),
                );
            }
        });
        assert_eq!(allocations.count_total, 0, "{allocations:?}");
    }
    assert_eq!(budget.peak(), 0);
}

fn retained_operand(ty: ColumnType) -> ScalarExpr {
    ScalarExpr::TypedLiteral {
        value: Value::Null,
        ty: "retained input".into(),
        bound_type: Some(ty),
        collation_oid: None,
        composite_source: None,
        parameter_index: None,
    }
}

#[test]
fn real_and_negation_read_bound_numeric_types_without_scratch() {
    let schema = RowSchema::default();
    let budget = MemoryBudget::new(0);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    for (ty, is_real, value, expected) in [
        (
            domain(ColumnType::Real),
            true,
            Value::Float(0.5),
            Value::Float(-0.5),
        ),
        (
            ColumnType::DoublePrecision,
            false,
            Value::Float(0.5),
            Value::Float(-0.5),
        ),
        (
            ColumnType::SmallInteger,
            false,
            Value::Int(-10),
            Value::Int(10),
        ),
    ] {
        let operand = retained_operand(ty);
        let allocations = allocation_counter::measure(|| {
            for _ in 0..10_000 {
                assert_eq!(
                    scalar_operand_is_real_with_control(&operand, &schema, &[], &control).unwrap(),
                    is_real
                );
                let source =
                    scalar_negation_source_with_control(&operand, &schema, &[], &control).unwrap();
                assert_eq!(
                    *ScalarNegationSource::negate_with_control(source.as_ref(), &value, &control)
                        .unwrap(),
                    expected
                );
            }
        });
        assert_eq!(allocations.count_total, 0);
    }
    let source = scalar_negation_source_with_control(
        &retained_operand(ColumnType::SmallInteger),
        &schema,
        &[],
        &control,
    )
    .unwrap();
    assert_eq!(
        ScalarNegationSource::negate_with_control(
            source.as_ref(),
            &Value::Int(i64::from(i16::MIN)),
            &control
        )
        .unwrap_err()
        .sqlstate(),
        Some("22003")
    );
    assert_eq!(
        *ScalarNegationSource::negate_with_control(source.as_ref(), &Value::Null, &control)
            .unwrap(),
        Value::Null
    );
    token.cancel();
    assert_eq!(
        ScalarNegationSource::negate_with_control(source.as_ref(), &Value::Null, &control)
            .unwrap_err()
            .sqlstate(),
        Some("57014")
    );
    assert_eq!(budget.peak(), 0);
}

#[test]
fn operand_aliases_and_user_type_identifiers_keep_their_sql_width_and_diagnostics() {
    let schema = RowSchema::default();
    let control = ProductionControl::uncontrolled();
    for spelling in [
        "real",
        "float(12)",
        r#"pg_catalog."float4""#,
        "double precision",
        "boolean",
        "app.missing",
    ] {
        let expression = ScalarExpr::Cast {
            expr: Box::new(ScalarExpr::Literal(Value::Null)),
            ty: spelling.into(),
            implicit: false,
        };
        let name = scalar_operand_type_name(&expression, &schema, &[]).unwrap();
        let expected = matches!(ColumnType::from_sql_name(&name), Ok(ColumnType::Real));
        assert_eq!(
            scalar_operand_is_real_with_control(&expression, &schema, &[], &control).unwrap(),
            expected,
            "{spelling}"
        );
        let source =
            scalar_negation_source_with_control(&expression, &schema, &[], &control).unwrap();
        for value in [
            Value::Null,
            Value::Float(0.125),
            Value::Int(i64::from(i16::MIN)),
        ] {
            let canonical = |res: Result<Produced<Value>, SQLError>| {
                res.map(|v| v.into_uncontrolled().unwrap())
                    .map_err(|error| (error.sqlstate().map(str::to_owned), error.to_string()))
            };
            assert_eq!(
                canonical(ScalarNegationSource::negate_with_control(
                    source.as_ref(),
                    &value,
                    &control
                )),
                canonical(crate::expr::negate_value_with_control(
                    &value,
                    Some(&name),
                    &control
                )),
                "{spelling}"
            );
        }
    }
    for name in ["int2", "INT2", "smallint", "custom_type"] {
        let ty = ColumnType::Enum(crate::ast::EnumTypeReference {
            schema: "app".into(),
            name: name.into(),
            oid: 20001,
            array_oid: 20002,
        });
        let expected = integer_width_for_type(&ty.sql_name());
        let operand = retained_operand(ty);
        assert_eq!(
            scalar_integer_operation_width_with_control(&operand, &operand, &schema, &[], &control)
                .unwrap(),
            expected,
            "{name}"
        );
    }
}

#[test]
fn optional_operand_inference_does_not_swallow_allocation_failure() {
    let budget = MemoryBudget::new(1024);
    let token = CancellationToken::new();
    let control = ProductionControl::new(&budget, &token, &token);
    let held = control.copy_text("previous result").unwrap();
    let retained = budget.used();
    let ty = ColumnType::Domain {
        collation_oid: None,
        schema: "app".into(),
        name: "n".repeat(4096),
        oid: 91_002,
        array_oid: None,
        base: Box::new(ColumnType::Integer),
    };
    let schema = RowSchema::with_types(vec!["value".into()], vec![Some(ty)]);
    let expression = ScalarExpr::Column("value".into());
    assert_eq!(
        scalar_operand_type_name_with_control(&expression, &schema, &[], &control)
            .unwrap_err()
            .sqlstate(),
        Some("53200")
    );
    assert_eq!(
        scalar_integer_operation_width_with_control(
            &expression,
            &expression,
            &schema,
            &[],
            &control
        )
        .unwrap_err()
        .sqlstate(),
        Some("53200")
    );
    assert_eq!(budget.used(), retained);
    assert_eq!(&*held, "previous result");
    drop(held);
    assert_eq!(budget.used(), 0);
}

#[test]
fn optional_operand_paths_check_both_cancellation_scopes() {
    let budget = MemoryBudget::new(1024);
    let schema = RowSchema::default();
    for cancel_original in [true, false] {
        let original = CancellationToken::new();
        let invoking = CancellationToken::new();
        let control = ProductionControl::new(&budget, &original, &invoking);
        if cancel_original {
            original.cancel();
        } else {
            invoking.cancel();
        }
        let expression = ScalarExpr::Literal(Value::Str("unknown".into()));
        assert_eq!(
            scalar_operand_type_name_with_control(&expression, &schema, &[], &control)
                .unwrap_err()
                .sqlstate(),
            Some("57014")
        );
        assert_eq!(
            scalar_integer_operation_width_with_control(
                &expression,
                &expression,
                &schema,
                &[],
                &control
            )
            .unwrap_err()
            .sqlstate(),
            Some("57014")
        );
        assert_eq!(budget.used(), 0);
    }
}
