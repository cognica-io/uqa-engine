//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{variants::operand, ProductionControl, SQLError, ScalarEvalContext, ScalarExpr, Value};
use crate::{scalar::PreparedExpressions, OwnedPhysicalRow, PhysicalRow, RowSchema};
use uqa_core::{memory::MemoryBudget, CancellationToken};
use uqa_sql::{ir::ScalarOperand, ColumnType};

#[test]
fn read_only_operands_borrow_only_resolved_leaves_of_the_current_row() {
    let control = ProductionControl::uncontrolled();
    let schema = |columns: [&str; 2]| {
        RowSchema::with_qualified_types(
            "source",
            columns.into_iter().map(String::from).collect(),
            vec![Some(ColumnType::Text), Some(ColumnType::Text)],
        )
    };
    let original = schema(["other", "item"]);
    let reordered = schema(["item", "other"]);
    for expr in [
        ScalarExpr::Column("item".into()),
        ScalarExpr::QualifiedColumn {
            qualifier: "source".into(),
            column: "item".into(),
        },
    ] {
        let prepared = PreparedExpressions::scalar(expr);
        for (layout, fields, expected, borrow) in [
            (&original, ["a", "first"], "first", false),
            (&original, ["b", "second"], "second", true),
            (&reordered, ["third", "c"], "third", false),
            (&original, ["d", "last"], "last", true),
        ] {
            let row = OwnedPhysicalRow::new(
                layout.clone(),
                PhysicalRow::from_values(
                    fields.into_iter().map(|v| Value::Str(v.into())).collect(),
                ),
            );
            let context = ScalarEvalContext::from_row_lookup(&row, &[])
                .with_function_states(prepared.calls())
                .with_row_schema(layout);
            let read = operand(&prepared, &context, &control).unwrap();
            assert_eq!(*read, Value::Str(expected.into()));
            assert_eq!(matches!(read, ScalarOperand::Borrowed(_)), borrow);
        }
    }
}

#[test]
fn literal_operands_preserve_nested_ownership_memory_refusal_and_cancellation() {
    let context = ScalarEvalContext::new(None, &[]);
    let control = ProductionControl::uncontrolled();
    let nested = ScalarExpr::Literal(Value::List(vec![Value::Int(1)]));
    assert!(matches!(
        operand(&nested, &context, &control).unwrap(),
        ScalarOperand::Owned(_)
    ));
    let text = Value::Str("admitted bytes".into());
    let constant = uqa_sql::ir::RetainedConstantValue::from_produced(
        control.copy_value(&text).unwrap(),
        &control,
    )
    .unwrap();
    for expr in [
        ScalarExpr::RetainedLiteral(uqa_sql::ir::RetainedScalarLiteral::new(
            constant,
            Some(ColumnType::Text),
            Some("text".into()),
            None,
        )),
        ScalarExpr::Literal(text.clone()),
        ScalarExpr::TypedLiteral {
            collation_oid: None,
            composite_source: None,
            value: text.clone(),
            ty: "text".into(),
            bound_type: None,
            parameter_index: None,
        },
    ] {
        assert!(
            matches!(operand(&expr, &context, &control).unwrap(), ScalarOperand::Borrowed(value) if value == &text)
        );
        let budget = MemoryBudget::new(1);
        let token = CancellationToken::new();
        let limited = ProductionControl::new(&budget, &token, &token);
        assert!(matches!(
            operand(&expr, &context, &limited),
            Err(SQLError::Memory(_))
        ));
        token.cancel();
        assert!(matches!(
            operand(&expr, &context, &limited),
            Err(SQLError::Cancelled(_))
        ));
    }
}
