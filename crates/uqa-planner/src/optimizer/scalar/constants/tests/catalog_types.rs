//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Constant folding requires the type selected by the catalog, including for NULL input.

use super::*;
use uqa_sql::routines::declaration::RoutineTypeCatalog;

pub(super) struct Catalog;

impl RoutineTypeCatalog for Catalog {
    fn try_describe_table(&self, _: &str) -> Result<Option<Vec<uqa_sql::ast::ColumnDef>>, String> {
        Ok(None)
    }

    fn resolve_catalog_column_type(&self, name: &str) -> Option<ColumnType> {
        if name == "enum#50020" {
            Some(ColumnType::Enum(uqa_sql::ast::EnumTypeReference {
                schema: "first".into(),
                name: "labels".into(),
                oid: 50_020,
                array_oid: 50_021,
            }))
        } else if name == "text" {
            Some(ColumnType::Domain {
                collation_oid: None,
                schema: "first".into(),
                name: "text".into(),
                oid: 50_010,
                array_oid: Some(50_011),
                base: Box::new(ColumnType::Text),
            })
        } else {
            ColumnType::from_sql_name(name).ok()
        }
    }

    fn resolve_catalog_column_type_name(&self, name: &str) -> Result<ColumnType, SQLError> {
        self.resolve_catalog_column_type(name)
            .ok_or_else(|| SQLError::Internal(format!("unknown test type {name}")))
    }

    fn resolve_catalog_user_type_by_oid(&self, _: u32) -> Option<ColumnType> {
        None
    }

    fn require_type_usage(&self, _: &ColumnType) -> Result<(), SQLError> {
        Ok(())
    }

    fn format_type(&self, ty: &ColumnType) -> Result<String, SQLError> {
        Ok(ty.sql_name())
    }

    fn composite_types(&self) -> Option<&dyn uqa_sql::expr::composites::CompositeTypeCatalog> {
        Some(self)
    }
}

impl uqa_sql::expr::composites::CompositeTypeCatalog for Catalog {
    fn composite_type(
        &self,
        oid: u32,
    ) -> Result<Option<std::sync::Arc<uqa_sql::expr::composites::CompositeTypeDescriptor>>, SQLError>
    {
        use uqa_sql::expr::composites::{CompositeAttribute, CompositeTypeDescriptor};
        Ok((oid == 20_001).then(|| {
            std::sync::Arc::new(CompositeTypeDescriptor {
                type_oid: oid,
                relation_oid: 20_002,
                dropped: Vec::new(),
                attributes: [("a", ColumnType::Integer), ("b", ColumnType::Text)]
                    .into_iter()
                    .enumerate()
                    .map(|(index, (name, ty))| CompositeAttribute {
                        name: name.into(),
                        ty,
                        collation_oid: None,
                        number: index as i16 + 1,
                    })
                    .collect(),
            })
        }))
    }
}

#[test]
fn physical_composite_constant_fields_fold_with_their_selected_type() {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let fields = vec![
        ("a".into(), Value::Int(7)),
        ("b".into(), Value::Str("tail".into())),
    ];
    let value = Value::Record(uqa_core::RecordValue::from_parts(
        fields.clone(),
        Some(20_001),
    ));
    let value = uqa_sql::expr::composites::retain_value_with_control(
        control.copy_value(&value).unwrap(),
        Some(&Catalog),
        &control,
    )
    .unwrap()
    .into_uncontrolled()
    .unwrap();
    let ty = ColumnType::Composite(uqa_sql::ast::CompositeTypeReference {
        schema: "public".into(),
        name: "pair".into(),
        oid: 20_001,
        relation_oid: 20_002,
        array_oid: 20_003,
    });
    let literal = ScalarExpr::TypedLiteral {
        value,
        ty: ty.catalog_name(),
        bound_type: Some(ty),
        parameter_index: None,
        collation_oid: None,
        composite_source: None,
    };
    for ((name, expected), (number, result_type)) in fields
        .into_iter()
        .zip([(1, ColumnType::Integer), (2, ColumnType::Text)])
    {
        let mut call = bound_call(
            FunctionBinding::dispatched(uqa_sql::ast::FunctionDispatch::FieldSelect),
            vec![literal.clone(), ScalarExpr::Literal(Value::Str(name))],
        );
        let ScalarExpr::Func {
            binding: Some(binding),
            ..
        } = &mut call
        else {
            unreachable!()
        };

        binding.set_composite_field(uqa_sql::ast::CompositeFieldBinding {
            type_oid: 20_001,
            number,
            result_type: result_type.clone(),
            collation_oid: None,
            dropped: false,
            changed_type: None,
        });
        let folded = fold_authorized_literal(
            call,
            |_| panic!("selected physical constant"),
            None,
            Some(&Catalog),
            None,
        )
        .unwrap();
        let ScalarExpr::TypedLiteral {
            value: Value::Datum(datum),
            bound_type,
            ..
        } = folded
        else {
            panic!("typed physical field")
        };
        assert_eq!(bound_type, Some(result_type));
        assert_eq!(uqa_sql::expr::datums::read(&datum).unwrap(), expected);
    }
}

impl FunctionTypeResolver for Catalog {
    fn resolve_type_name(&self, name: &str) -> Result<Option<ColumnType>, SQLError> {
        self.resolve_catalog_column_type_name(name).map(Some)
    }

    fn resolve_function_type(
        &self,
        _: &str,
        _: Option<&uqa_sql::ast::FunctionBinding>,
        _: &[Option<String>],
        _: &[Option<ColumnType>],
        _: bool,
    ) -> Result<Option<ColumnType>, SQLError> {
        Ok(None)
    }
}

#[test]
fn a_free_type_identifier_cannot_fold_before_catalog_selection() {
    for value in [Value::Null, Value::Str("x".into())] {
        let cast = ScalarExpr::Cast {
            implicit: false,
            expr: Box::new(ScalarExpr::Literal(value)),
            ty: "text".into(),
        };
        for types in [None, Some(&Catalog as &dyn RoutineTypeCatalog)] {
            assert_eq!(
                fold_authorized_literal(
                    cast.clone(),
                    |_| panic!("domain input cannot be folded"),
                    None,
                    types,
                    None,
                )
                .unwrap(),
                cast,
            );
            assert!(!is_constant(&cast, types, None));
        }
    }
}

#[test]
fn immutable_conversions_of_declared_values_keep_the_catalog_for_nested_expressions() {
    let domain = Catalog.resolve_catalog_column_type("text").unwrap();
    let source = ColumnType::Array(Box::new(domain));
    let cast = ScalarExpr::Cast {
        implicit: false,
        expr: Box::new(ScalarExpr::TypedLiteral {
            value: Value::Array(
                uqa_core::ArrayValue::with_lower_bounds(vec![Value::Str("2".into())], vec![0])
                    .unwrap(),
            ),
            ty: source.catalog_name(),
            bound_type: Some(source),
            parameter_index: None,
            collation_oid: None,
            composite_source: None,
        }),
        ty: ColumnType::Array(Box::new(ColumnType::Integer)).catalog_name(),
    };
    let nested = ScalarExpr::IsNull {
        expr: Box::new(cast.clone()),
        negated: false,
    };
    for expression in [cast, nested] {
        assert!(matches!(
            eligibility::evaluation(&expression, None, None, &ProductionControl::uncontrolled())
                .unwrap(),
            Some(eligibility::ConstantEvaluation::Catalog)
        ));
        let preserved = fold_literal_expression(expression.clone(), |_| {
            panic!("standalone evaluator received a catalog-dependent conversion")
        })
        .unwrap();
        assert_eq!(preserved, expression);
    }
}

#[test]
fn selected_builtin_identity_keeps_ordinary_constant_folding() {
    for types in [None, Some(&Catalog as &dyn RoutineTypeCatalog)] {
        let cast = ScalarExpr::Cast {
            implicit: false,
            expr: Box::new(ScalarExpr::Literal(Value::Str("x".into()))),
            ty: ColumnType::Text.catalog_name(),
        };
        assert!(is_constant(&cast, types, None));
        let folded = fold_authorized_literal(
            cast,
            uqa_execution::scalar::eval_constant_scalar,
            None,
            types,
            None,
        )
        .unwrap();
        assert!(
            matches!(folded, ScalarExpr::TypedLiteral { value: Value::Str(text), bound_type: Some(ColumnType::Text), .. } if text == "x")
        );
    }
}

#[test]
fn retained_enum_constants_use_the_same_catalog_during_inference_and_coercion() {
    let literal = |key| ScalarExpr::TypedLiteral {
        value: Value::Enum(uqa_core::EnumValue::new(
            50_020,
            uqa_core::EnumLabelKey::from_bytes(vec![key]).unwrap(),
        )),
        ty: "enum#50020".into(),
        bound_type: None,
        parameter_index: None,
        collation_oid: None,
        composite_source: None,
    };
    for key in [1, 2] {
        for op in [
            uqa_sql::ast::BinaryOp::Equal,
            uqa_sql::ast::BinaryOp::NotEqual,
        ] {
            let expression = ScalarExpr::Binary {
                op,
                lhs: Box::new(literal(1)),
                rhs: Box::new(literal(key)),
            };
            let expected = (key == 1) == (op == uqa_sql::ast::BinaryOp::Equal);
            let folded = fold_authorized_literal(
                expression,
                uqa_execution::scalar::eval_constant_scalar,
                None,
                Some(&Catalog),
                Some(&Catalog),
            )
            .unwrap();
            assert_eq!(folded, ScalarExpr::Literal(Value::Bool(expected)));
        }
    }
}

#[test]
fn explicit_text_search_configurations_require_the_catalog_during_folding() {
    let ty = ColumnType::Regconfig;
    for name in ["to_tsvector", "pg_catalog.to_tsquery"] {
        let config = ScalarExpr::TypedLiteral {
            value: Value::Int(i64::from(
                uqa_sql::catalog::text_search::SIMPLE_CONFIGURATION_OID,
            )),
            ty: ty.catalog_name(),
            bound_type: Some(ty.clone()),
            parameter_index: None,
            collation_oid: None,
            composite_source: None,
        };
        let conversion = fixed_call(
            name,
            &[ty.clone(), ColumnType::Text],
            vec![config, ScalarExpr::Literal(Value::Str("Hello".into()))],
        );
        let nested = ScalarExpr::IsNull {
            expr: Box::new(conversion.clone()),
            negated: false,
        };
        for expression in [conversion, nested] {
            assert!(matches!(
                eligibility::evaluation(
                    &expression,
                    None,
                    None,
                    &ProductionControl::uncontrolled()
                )
                .unwrap(),
                Some(eligibility::ConstantEvaluation::Catalog)
            ));
            let preserved =
                fold_literal_expression(expression.clone(), |_| panic!("missing catalog")).unwrap();
            assert_eq!(preserved, expression);
        }
    }
}
