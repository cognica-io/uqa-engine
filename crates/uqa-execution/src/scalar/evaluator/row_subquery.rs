//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Evaluate the selected operators on the corresponding subquery output columns.

use super::{
    eval_scalar_inner, evaluate_items,
    variants::{operand_type, row_expression_field},
    ProductionControl, ScalarEvalContext, ScalarExpr, SubqueryId,
};
use crate::{
    batch::OwnedPhysicalRow,
    scalar::{QuantifiedRowTest, RowSubqueryTest},
};
use uqa_core::Value;
use uqa_sql::{
    ast::{BinaryOp, ComparisonOperator, Quantifier},
    expr::RowLookup,
    type_resolution::{self, RowExpressionField},
    RowSchema, SQLError,
};

pub(super) fn single(
    op: ComparisonOperator,
    lhs: &ScalarExpr,
    items: &[ScalarExpr],
    index: SubqueryId,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<bool>, SQLError> {
    let compare = |read: &mut dyn FnMut() -> Result<Option<OwnedPhysicalRow>, SQLError>| {
        compare_fields(op, lhs, items, context, control, None, read)
    };
    run(index, context, &RowSubqueryTest::Single(&compare))
}

pub(super) fn membership(
    lhs: &ScalarExpr,
    items: &[ScalarExpr],
    index: SubqueryId,
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<bool>, SQLError> {
    let can_hash = |schema: &RowSchema| {
        for (position, item) in items.iter().enumerate() {
            let left = operand_type(item, context, control)?;
            let right = schema.column_type(position);
            let selected = type_resolution::binary_operator_types_with_control(
                BinaryOp::Equal,
                left.as_deref(),
                right,
                control,
            )?;
            let op = type_resolution::binary_operator_catalog_entry(
                BinaryOp::Equal,
                [&selected[0], &selected[1]],
            )?;
            if !u32::try_from(op.oid)
                .ok()
                .and_then(uqa_sql::catalog::operators::builtin_operator)
                .is_some_and(|operator| operator.can_hash)
            {
                return Ok(false);
            }
        }
        Ok(true)
    };
    let compare = |row: &OwnedPhysicalRow, probe: Option<&[Value]>| {
        compare_fields(
            ComparisonOperator::Equal,
            lhs,
            items,
            context,
            control,
            probe,
            || Ok(Some(row.clone())),
        )
    };
    run(
        index,
        context,
        &RowSubqueryTest::Quantified(QuantifiedRowTest {
            quantifier: Quantifier::Any,
            can_hash: &can_hash,
            evaluate_probe: &|| evaluate_items(items, context, control),
            compare: &compare,
        }),
    )
}

fn run(
    index: SubqueryId,
    context: &ScalarEvalContext<'_>,
    test: &RowSubqueryTest<'_>,
) -> Result<Option<bool>, SQLError> {
    let runner = context
        .subquery_runner()
        .ok_or_else(|| SQLError::Unsupported("physical subquery requires a plan runner".into()))?;
    match context.physical_outer_row() {
        Some((schema, row)) => {
            runner.compare_row_subquery_physical(index, schema, row, context.params(), test)
        }
        None => runner.compare_row_subquery(index, context.outer_row(), context.params(), test),
    }
}

fn compare_fields(
    op: ComparisonOperator,
    lhs: &ScalarExpr,
    items: &[ScalarExpr],
    context: &ScalarEvalContext<'_>,
    control: &ProductionControl<'_>,
    probe: Option<&[Value]>,
    read: impl FnOnce() -> Result<Option<OwnedPhysicalRow>, SQLError>,
) -> Result<Option<bool>, SQLError> {
    let mut read = Some(read);
    let mut output = None;
    uqa_sql::expr::eval_typed_row_comparison_pairs_with_control(
        op,
        [items.len(); 2],
        control,
        context.function_hook(),
        context.enum_binary_comparison_state(lhs),
        |index| {
            let item = &items[index];
            let field = row_expression_field(item, context, control)?;
            let left = match probe {
                Some(values) => control.copy_value(&values[index])?,
                None => eval_scalar_inner(item, context, control)?,
            };
            if let Some(read) = read.take() {
                output = read()?;
                if let Some(row) = &output {
                    type_resolution::validate_row_subquery_width(items.len(), row.schema.len())?;
                }
            }
            let value = output
                .as_ref()
                .and_then(|row| row.positional_column(index))
                .unwrap_or(&Value::Null);
            let right_field = output
                .as_ref()
                .and_then(|row| RowExpressionField::query_output(&row.schema, index));
            Ok([(left, field), (control.copy_value(value)?, right_field)])
        },
    )
}
