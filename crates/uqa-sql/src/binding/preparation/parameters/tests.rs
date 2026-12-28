//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::super::tests::NoRoutines;
use super::*;
use crate::expr::enums::{EnumLabelCatalog, EnumTypeLabel, EnumTypeLabels};
use std::sync::Arc;
use uqa_core::EnumLabelKey;

#[test]
fn text_input_keeps_its_original_allocation_during_schema_and_plan_binding() {
    use uqa_core::{memory::MemoryBudget, CancellationToken};

    let payload = "x".repeat(2 << 20);
    let expression = ScalarExpr::Literal(Value::Str(payload.clone()));
    for capture in [false, true] {
        let budget = MemoryBudget::new(payload.len() + (64 << 10));
        let token = CancellationToken::new();
        let control = ProductionControl::new(&budget, &token, &token);
        let mut parameters = if capture {
            ParameterTypes::with_input_constants_with_control(&[], None, None, None, &control)
        } else {
            ParameterTypes::new_with_control(&[], &control)
        }
        .unwrap();
        let text = control.copy_text(&payload).unwrap();
        let pointer = text.as_ptr();
        let mut inferred = ExpressionType::unknown_literal_produced(&expression, text);
        parameters
            .coerce_unknown(&mut inferred, &ColumnType::Text)
            .unwrap();
        assert_eq!(inferred.ty.as_deref(), Some(&ColumnType::Text));
        if capture {
            let constant = parameters.take_literal(&expression).unwrap().unwrap();
            let ScalarExpr::TypedLiteral {
                value: Value::Str(text),
                ..
            } = &*constant.expression
            else {
                panic!("expected a typed text literal");
            };
            assert_eq!(text, &payload);
            assert_eq!(text.as_ptr(), pointer);
            assert!(!constant.session_dependent);
        }
        drop((inferred, parameters));
        assert_eq!(budget.used(), 0);
    }
}

#[test]
fn interval_input_applies_fields_before_parameter_type_modifiers_are_removed() {
    let expression = ScalarExpr::Literal(Value::Str("1-2".into()));
    let target = ColumnType::from_sql_name("interval year").unwrap();
    let mut parameters = ParameterTypes::with_input_constants(&[], None, None, None);
    let mut inferred = ExpressionType::unknown_literal(&expression, "1-2".into());
    parameters.coerce_unknown(&mut inferred, &target).unwrap();
    assert_eq!(inferred.ty.as_deref(), Some(&ColumnType::Interval));
    assert!(matches!(
        &*parameters
            .take_literal(&expression)
            .unwrap()
            .unwrap()
            .expression,
        ScalarExpr::TypedLiteral {
            value: Value::Temporal(uqa_core::TemporalValue::Interval {
                months: 12,
                days: 0,
                micros: 0
            }),
            ..
        }
    ));
}

#[test]
fn copied_membership_constants_keep_input_cache_volatility() {
    for (text, target, reusable) in [
        ("1", ColumnType::Integer, true),
        ("hello", ColumnType::Text, true),
        // An ISO date reads the same under every DateStyle; a two-digit leading field takes the order DateStyle selects, and the special values resolve against the transaction clock.
        ("2020-02-03", ColumnType::Date, true),
        ("02-03-2020", ColumnType::Date, false),
        ("today", ColumnType::Date, false),
        ("epoch", ColumnType::Timestamp, true),
        ("now", ColumnType::Timestamp, false),
        ("1 day", ColumnType::Interval, true),
        ("-1 2:03:04", ColumnType::Interval, false),
    ] {
        for collated in [false, true] {
            let clause = if collated { " COLLATE \"C\"" } else { "" };
            let crate::Statement::Select(query) =
                crate::compile(&format!("SELECT '{text}'{clause}"))
                    .unwrap()
                    .remove(0)
            else {
                panic!("query")
            };
            let expression =
                crate::plan::ExpressionPlan::lower(query.projections[0].expr.clone()).scalar;
            let mut parameters = ParameterTypes::with_input_constants(&[], None, None, None);
            let argument = crate::catalog::collations::expression::scalar_clause(&expression)
                .unwrap()
                .map_or(&expression, |clause| clause.argument);
            let mut inferred = ExpressionType::unknown_literal(argument, text.into());
            if collated {
                parameters
                    .retain_collation(&expression, &mut inferred, 950)
                    .unwrap();
            }
            parameters.coerce_unknown(&mut inferred, &target).unwrap();
            let constant = parameters.take_literal(&expression).unwrap().unwrap();
            parameters
                .retain_membership(
                    &expression,
                    super::super::membership::MembershipAnalysis {
                        array_binding: None,
                        array_items: super::super::ownership::AnalysisVec::Ordinary(Vec::new()),
                        array_coercions: super::super::ownership::AnalysisVec::Ordinary(Vec::new()),
                        left_constants: super::super::ownership::AnalysisVec::Ordinary(vec![Some(
                            constant,
                        )]),
                    },
                )
                .unwrap();
            let constants = parameters.take_input_constants();
            assert!(constants.0.is_empty());
            assert_eq!(
                constants.reusable_across_messages(),
                reusable,
                "{target:?}, collated={collated}"
            );
        }
    }
}

struct Labels(&'static str);

impl EnumLabelCatalog for Labels {
    fn enum_type_labels(&self, oid: u32) -> Result<Option<Arc<EnumTypeLabels>>, SQLError> {
        Ok((oid == 16_384).then(|| {
            Arc::new(EnumTypeLabels {
                type_oid: oid,
                labels: vec![EnumTypeLabel {
                    oid: 16_386,
                    key: EnumLabelKey::from_bytes(vec![0x80]).unwrap(),
                    label: self.0.into(),
                }],
            })
        }))
    }
    fn enum_label_uncommitted(&self, _: u32) -> bool {
        false
    }
    fn enum_type_name(&self, _: u32) -> Result<Option<String>, SQLError> {
        Ok(Some("color".into()))
    }
    fn has_enum_types(&self) -> bool {
        true
    }
}

#[test]
fn retained_enum_inputs_keep_label_identity_and_array_bounds_after_rename() {
    let scalar = ColumnType::Enum(crate::ast::EnumTypeReference {
        schema: "public".into(),
        name: "color".into(),
        oid: 16_384,
        array_oid: 16_385,
    });
    for (sql, target) in [
        ("SELECT 'old'", scalar.clone()),
        (
            "SELECT '[0:1]={old,NULL}'",
            ColumnType::Array(Box::new(scalar)),
        ),
    ] {
        let mut plan = UnifiedPlan::lower(crate::compile(sql).unwrap().remove(0));
        let mut parameters =
            ParameterTypes::with_input_constants(&[], None, Some(&Labels("old")), None);
        plan.visit_scalar_expressions(&mut |expression| {
            let ScalarExpr::Literal(Value::Str(text)) = expression else {
                panic!("literal");
            };
            parameters
                .coerce_unknown(
                    &mut ExpressionType::unknown_literal(expression, text.clone()),
                    &target,
                )
                .unwrap();
        });
        parameters
            .take_input_constants()
            .apply(&mut plan, &NoRoutines, &[])
            .unwrap();
        plan.visit_scalar_expressions(&mut |expression| {
            let ScalarExpr::TypedLiteral { value, .. } = expression else {
                panic!("typed input");
            };
            let renamed =
                crate::expr::enums::render_enum_labels(Some(&Labels("new")), value).unwrap();
            match renamed {
                Value::Str(text) => assert_eq!(text, "new"),
                Value::Array(array) => {
                    assert_eq!(array.lower_bounds(), [0]);
                    assert_eq!(array.elements(), [Value::Str("new".into()), Value::Null]);
                }
                other => panic!("unexpected enum output: {other:?}"),
            }
        });
    }
}

fn domain_array() -> ColumnType {
    ColumnType::Array(Box::new(ColumnType::Domain {
        collation_oid: None,
        schema: "public".into(),
        name: "positive".into(),
        oid: 16_384,
        array_oid: Some(16_385),
        base: Box::new(ColumnType::Integer),
    }))
}

#[derive(Default)]
struct Inputs(std::cell::Cell<usize>);

impl crate::expr::CatalogInputFunctions for Inputs {
    fn read_unknown_input(&self, text: &str, target: &ColumnType) -> Result<Value, SQLError> {
        assert_eq!(*target, domain_array());
        self.0.set(self.0.get() + 1);
        crate::expr::cast_value_from(&Value::Str(text.into()), "integer[]", None)
    }
}

#[test]
fn domain_array_input_is_read_once_and_retains_element_identity_and_bounds() {
    let inputs = Inputs::default();
    let mut parameters = ParameterTypes::with_input_constants(&[], None, None, Some(&inputs));
    let mut plan = UnifiedPlan::lower(crate::compile("SELECT '[-1:0]={1,2}'").unwrap().remove(0));
    plan.visit_scalar_expressions(&mut |expression| {
        let ScalarExpr::Literal(Value::Str(text)) = expression else {
            panic!("unknown literal")
        };
        // An alias can revisit the same source leaf; its input effects belong to
        // the original leaf, not to the number of metadata consumers.
        for _ in 0..2 {
            let mut inferred = ExpressionType::unknown_literal(expression, text.clone());
            parameters
                .coerce_unknown(&mut inferred, &domain_array())
                .unwrap();
            assert_eq!(inferred.ty.as_deref(), Some(&domain_array()));
        }
    });
    assert_eq!(inputs.0.get(), 1);
    parameters
        .take_input_constants()
        .apply(&mut plan, &NoRoutines, &[])
        .unwrap();
    plan.visit_scalar_expressions(&mut |expression| {
        let ScalarExpr::TypedLiteral {
            value: Value::Array(array),
            bound_type,
            ..
        } = expression
        else {
            panic!("retained domain array")
        };
        assert_eq!(bound_type.as_ref(), Some(&domain_array()));
        assert_eq!(array.elements(), [Value::Int(1), Value::Int(2)]);
        assert_eq!(array.lower_bounds(), [-1]);
    });
}

#[test]
fn domain_array_metadata_inference_does_not_invoke_or_require_input_functions() {
    let inputs = Inputs::default();
    let mut parameters = ParameterTypes::new(&[]);
    parameters.inputs.catalog_inputs = Some(&inputs);
    let expression = ScalarExpr::Literal(Value::Str("{not read}".into()));
    let mut inferred = ExpressionType::unknown_literal(&expression, "{not read}".into());
    parameters
        .coerce_unknown(&mut inferred, &domain_array())
        .unwrap();
    assert_eq!(inferred.ty.as_deref(), Some(&domain_array()));
    assert_eq!(inputs.0.get(), 0);
    assert!(parameters.take_input_constants().0.is_empty());
}

#[test]
fn retaining_domain_array_input_requires_the_catalog_capability() {
    let mut parameters = ParameterTypes::with_input_constants(&[], None, None, None);
    let expression = ScalarExpr::Literal(Value::Str("{1}".into()));
    let mut inferred = ExpressionType::unknown_literal(&expression, "{1}".into());
    let failure = parameters
        .coerce_unknown(&mut inferred, &domain_array())
        .unwrap_err();
    assert!(failure
        .to_string()
        .contains("catalog input functions are unavailable"));
    assert!(parameters.take_input_constants().0.is_empty());
}

#[test]
fn scalar_domain_base_input_and_explicit_text_do_not_invoke_array_input() {
    let inputs = Inputs::default();
    let mut parameters = ParameterTypes::with_input_constants(&[], None, None, Some(&inputs));
    let mut expression = ScalarExpr::Literal(Value::Str("0".into()));
    let ColumnType::Array(ref domain) = domain_array() else {
        unreachable!()
    };
    let mut inferred = ExpressionType::unknown_literal(&expression, "0".into());
    parameters.coerce_unknown(&mut inferred, domain).unwrap();
    assert_eq!(inferred.ty.as_deref(), Some(domain.as_ref()));
    parameters
        .take_input_constants()
        .apply_expression(&mut expression)
        .unwrap();
    assert!(matches!(
        expression,
        ScalarExpr::TypedLiteral {
            value: Value::Int(0),
            bound_type: Some(ColumnType::Integer),
            ..
        }
    ));
    let mut typed_text = ExpressionType::resolved(Some(ColumnType::Text));
    parameters
        .coerce_unknown(&mut typed_text, &domain_array())
        .unwrap();
    assert_eq!(typed_text.ty.as_deref(), Some(&ColumnType::Text));
    assert_eq!(inputs.0.get(), 0);
}
