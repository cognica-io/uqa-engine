//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Positional USING equality retains each coercion and scalar constructor independently.

use crate::{
    ast::BinaryOp, plan::OwnedScalarExpr, production::Buffer, ColumnType, RowSchema, SQLError,
    ScalarExpr,
};
use uqa_core::memory::ProductionControl;

pub fn join_using_predicate_owned(
    using: &super::ResolvedJoinUsing,
    left: &RowSchema,
    right: &RowSchema,
    control: &ProductionControl<'_>,
) -> Result<Option<OwnedScalarExpr>, SQLError> {
    control.check()?;
    let mut predicates = Buffer::new(control);
    for column in &using.columns {
        let target = |index| {
            column.operator.as_deref().map_or_else(
                || column.comparison_type.as_ref(),
                |op| op.arguments.get(index),
            )
        };
        let lhs = column_expression(
            column.left,
            left.column_type(column.left),
            target(0),
            control,
        )?;
        let rhs = column_expression(
            left.len() + column.right,
            right.column_type(column.right),
            target(1),
            control,
        )?;
        if let Some(operator) = &column.operator {
            predicates.push(
                OwnedScalarExpr::call(
                    control.copy_text(&operator.procedure.name)?,
                    Some(operator.procedure.clone_with_control(control)?),
                    [lhs, rhs].into_iter(),
                    control,
                )?,
                control,
            )?;
            continue;
        }
        let derivation = |schema: &RowSchema, position| {
            crate::catalog::collations::derivation::Derivation::column(
                schema.column_collation(position).unwrap_or(0),
                schema.column_type(position),
            )
        };
        let oid = derivation(left, column.left)
            .combine(derivation(right, column.right))
            .oid();
        let op = BinaryOp::Equal.with_input_collation(
            column
                .comparison_type
                .as_ref()
                .filter(|ty| crate::schema::composites::type_is_collatable(ty))
                .and_then(|_| u32::try_from(oid).ok())
                .and_then(crate::catalog::collations::CollationSelection::from_oid),
        );
        predicates.push(OwnedScalarExpr::binary(op, lhs, rhs, control)?, control)?;
    }
    Ok(match predicates.len() {
        0 => None,
        1 => predicates.pop(),
        _ => Some(OwnedScalarExpr::boolean(
            predicates.into_iter(),
            true,
            control,
        )?),
    })
}

fn column_expression(
    position: usize,
    source: Option<&ColumnType>,
    target: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<OwnedScalarExpr, SQLError> {
    let expression = ScalarExpr::Position(position).copy_for_rewrite(control)?;
    match (source, target) {
        (Some(source), Some(target)) if source != target => Ok(OwnedScalarExpr::cast(
            expression,
            target.catalog_name_with_control(control)?,
            true,
            control,
        )?),
        _ => Ok(expression),
    }
}
