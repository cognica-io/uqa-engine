//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! USING resolution admits borrowed name indexes and independently retained output payloads.

use super::{
    ambiguous_using_column, missing_using_column, JoinUsing, ResolvedJoinColumn, ResolvedJoinUsing,
    RowSchema, SQLError,
};
use crate::type_resolution::{
    common_type_in_with_control, equality_operand_type_with_control, BinaryOperatorInput,
    CommonTypeContext,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionMap, ProductionVec};

mod predicate;
pub use predicate::join_using_predicate_owned;

pub(super) enum OutputColumn<'a> {
    Merged(&'a ResolvedJoinColumn),
    Left(usize),
    Right(usize),
}

pub(super) fn visit_column_order<'a>(
    kind: crate::ast::JoinKind,
    left_width: usize,
    right_width: usize,
    using: &'a ResolvedJoinUsing,
    control: &ProductionControl<'_>,
    mut visit: impl FnMut(OutputColumn<'a>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    let mut left_used = ProductionVec::new(*control);
    let mut right_used = ProductionVec::new(*control);
    for _ in 0..left_width {
        left_used.push_copy(false)?;
    }
    for _ in 0..right_width {
        right_used.push_copy(false)?;
    }
    for column in &using.columns {
        control.check()?;
        left_used.as_mut_slice()[column.left] = true;
        right_used.as_mut_slice()[column.right] = true;
        if kind == crate::ast::JoinKind::Cross {
            return Err(SQLError::Internal(
                "CROSS JOIN cannot carry a USING qualification".into(),
            ));
        }
        visit(OutputColumn::Merged(column))?;
    }
    for (position, used) in left_used.iter().enumerate() {
        control.check()?;
        if !used {
            visit(OutputColumn::Left(position))?;
        }
    }
    for (position, used) in right_used.iter().enumerate() {
        control.check()?;
        if !used {
            visit(OutputColumn::Right(position))?;
        }
    }
    Ok(())
}

/// Select only the logical join column names through the same ordered layout used by physical join binding.
pub fn join_using_column_names_with_control(
    kind: crate::ast::JoinKind,
    left: &RowSchema,
    right: &RowSchema,
    using: &ResolvedJoinUsing,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<String>>, SQLError> {
    let mut names = ProductionVec::new(*control);
    visit_column_order(kind, left.len(), right.len(), using, control, |column| {
        let name = match column {
            OutputColumn::Merged(column) => column.name.as_str(),
            OutputColumn::Left(position) => left
                .public_name(position)
                .unwrap_or(&left.columns()[position]),
            OutputColumn::Right(position) => right
                .public_name(position)
                .unwrap_or(&right.columns()[position]),
        };
        names.push_produced(control.copy_text(name)?)?;
        Ok(())
    })?;
    Ok(names.finish()?)
}

type Positions<'s, 'c> = ProductionMap<'c, &'s str, Option<usize>>;

fn positions<'s, 'c>(
    schema: &'s RowSchema,
    control: ProductionControl<'c>,
) -> Result<Positions<'s, 'c>, SQLError> {
    let mut positions = ProductionMap::new(control);
    for (position, identity) in schema.identities().iter().enumerate() {
        control.check()?;
        let name = identity.column();
        let unique = positions.get(name).is_none().then_some(position);
        positions.insert_copy(name, unique)?;
    }
    Ok(positions)
}

fn unique_position(
    positions: &Positions<'_, '_>,
    column: &str,
    side: &str,
) -> Result<usize, SQLError> {
    match positions.get(column) {
        None => Err(missing_using_column(column, side)),
        Some(Some(position)) => Ok(*position),
        Some(None) => Err(ambiguous_using_column(column, side)),
    }
}

/// Resolve the original USING/NATURAL namespace and coercions with the invoking request's admission and both cancellation scopes. The returned owner retains only its completed names, types, alias and column buffer; lookup scratch retires before return.
pub fn resolve_join_using_with_control(
    explicit: Option<&JoinUsing>,
    natural: bool,
    left: &RowSchema,
    right: &RowSchema,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ResolvedJoinUsing>>, SQLError> {
    resolve(
        explicit,
        natural,
        left,
        right,
        Selection::Operators(None),
        control,
    )
}

/// Derive the output columns for an already-bound join. Demand, correlation
/// and nullability analysis do not own the comparison predicate.
pub fn join_using_shape_with_control(
    explicit: Option<&JoinUsing>,
    natural: bool,
    left: &RowSchema,
    right: &RowSchema,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ResolvedJoinUsing>>, SQLError> {
    resolve(explicit, natural, left, right, Selection::Shape, control)
}

pub fn resolve_join_using_with_resolver(
    explicit: Option<&JoinUsing>,
    natural: bool,
    left: &RowSchema,
    right: &RowSchema,
    resolver: &dyn crate::FunctionTypeResolver,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ResolvedJoinUsing>>, SQLError> {
    resolve(
        explicit,
        natural,
        left,
        right,
        Selection::Operators(Some(resolver)),
        control,
    )
}

#[derive(Clone, Copy)]
enum Selection<'a> {
    Shape,
    Operators(Option<&'a dyn crate::FunctionTypeResolver>),
}

fn resolve(
    explicit: Option<&JoinUsing>,
    natural: bool,
    left: &RowSchema,
    right: &RowSchema,
    selection: Selection<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ResolvedJoinUsing>>, SQLError> {
    control.check()?;
    if explicit.is_none() && !natural {
        return Ok(None);
    }
    if explicit.is_some() && natural {
        return Err(SQLError::Internal(
            "JOIN cannot be both USING-qualified and NATURAL".into(),
        ));
    }
    let left_positions = positions(left, *control)?;
    let right_positions = positions(right, *control)?;
    let mut names = ProductionVec::new(*control);
    let mut seen = ProductionMap::new(*control);
    let alias = if let Some(using) = explicit {
        names.reserve(using.columns.len())?;
        for name in &using.columns {
            if seen.insert_copy(name.as_str(), ())?.is_some() {
                return Err(SQLError::Routine {
                    sqlstate: "42701".into(),
                    message: format!(
                        "column name \"{name}\" appears more than once in USING clause"
                    ),
                });
            }
            names.push_copy(name.as_str())?;
        }
        using.alias.as_deref()
    } else {
        for identity in left.identities() {
            control.check()?;
            let name = identity.column();
            if right_positions.get(name).is_some() && seen.insert_copy(name, ())?.is_none() {
                names.push_copy(name)?;
            }
        }
        None
    };
    drop(seen);
    if let Some(alias) = alias {
        if left.has_qualifier(alias) || right.has_qualifier(alias) {
            return Err(SQLError::Routine {
                sqlstate: "42712".into(),
                message: format!("table name \"{alias}\" specified more than once"),
            });
        }
    }
    let alias = alias.map(|alias| control.copy_text(alias)).transpose()?;
    let mut columns = ProductionVec::new(*control);
    columns.reserve(names.len())?;
    for name in names.iter() {
        control.check()?;
        let left_position = unique_position(&left_positions, name, "left")?;
        let right_position = unique_position(&right_positions, name, "right")?;
        columns.push_produced(column(
            name,
            left_position,
            right_position,
            left,
            right,
            selection,
            control,
        )?)?;
    }
    let columns = columns.finish()?;
    let (columns, mut memory) = columns.into_parts();
    let alias = alias.map(|alias| {
        let (alias, lease) = alias.into_parts();
        memory = control.combine(memory.take(), lease);
        alias
    });
    Ok(Some(
        control.finish(ResolvedJoinUsing { columns, alias }, memory)?,
    ))
}

fn column(
    name: &str,
    left_position: usize,
    right_position: usize,
    left: &RowSchema,
    right: &RowSchema,
    selection: Selection<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<ResolvedJoinColumn>, SQLError> {
    let mut operator = None;
    let mut comparison_type = None;
    let output_type = if let (Some(a), Some(b)) = (
        left.column_type(left_position),
        right.column_type(right_position),
    ) {
        if let Selection::Operators(resolver) = selection {
            let equality = BinaryOperatorInput::from(crate::ast::BinaryOp::Equal);
            if let Some(selected) = equality.select_call(&[Some(a), Some(b)], resolver, control)? {
                crate::type_resolution::boolean::require_argument_type(
                    Some(&selected.output),
                    "JOIN/USING",
                    resolver,
                )?;
                let allocation = control.reserve(size_of::<super::JoinOperator>())?;
                let (procedure, identity) = selected.binding.into_parts();
                let (arguments, signature) = selected.arguments.into_parts();
                operator = Some(control.finish(
                    Box::new(super::JoinOperator {
                        procedure,
                        arguments,
                    }),
                    control.combine(allocation, control.combine(identity, signature)),
                )?);
            } else {
                comparison_type = Some(equality_operand_type_with_control(a, b, control)?);
            }
        }
        Some(common_type_in_with_control(
            CommonTypeContext::JoinUsing,
            a,
            b,
            control,
        )?)
    } else {
        None
    };
    let name = control.copy_text(name)?;
    let (name, mut memory) = name.into_parts();
    let operator = operator.map(|op| {
        let (op, lease) = op.into_parts();
        memory = control.combine(memory.take(), lease);
        op
    });
    let comparison_type = comparison_type.map(|ty| {
        let (ty, lease) = ty.into_parts();
        memory = control.combine(memory.take(), lease);
        ty
    });
    let output_type = output_type.map(|ty| {
        let (ty, lease) = ty.into_parts();
        memory = control.combine(memory.take(), lease);
        ty
    });
    Ok(control.finish(
        ResolvedJoinColumn {
            name,
            left: left_position,
            right: right_position,
            comparison_type,
            operator,
            output_type,
        },
        memory,
    )?)
}

#[cfg(test)]
mod tests;
