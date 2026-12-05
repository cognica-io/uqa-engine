//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Compare pairs of ROW fields in SQL evaluation order.

use super::{
    collations, compare_declared_range, compare_nullable_with_catalog,
    compare_typed_values_with_catalog, equal_values, values_equal_nullable_with_catalog,
    EnumComparisonState, EnumLabelCatalog, Ordering, ProductionControl, Result, Value,
};
use crate::ast::ComparisonOperator;
use crate::catalog::collations::derivation::Derivation;
use crate::expr::{EngineHook, EngineValueCatalog, SQLRecordFields, SQLValueCatalog};
use crate::type_resolution::RowExpressionField;
use std::ops::Deref;
use uqa_core::{memory::Produced, RowValue};

/// Compare uncast ROW constructors when the caller supplies type OIDs and uses the default collation.
pub fn eval_row_comparison_with_control<T>(
    op: ComparisonOperator,
    left: &[T],
    right: &[T],
    control: &ProductionControl<'_>,
    engine: Option<&dyn EngineHook>,
    state: Option<&EnumComparisonState>,
    mut evaluate: impl FnMut(&T) -> Result<(Produced<Value>, Option<u32>)>,
) -> Result<Option<bool>> {
    compare_positions(
        op,
        [left.len(), right.len()],
        control,
        engine,
        state,
        |index| {
            let (lhs, lhs_oid) = evaluate(&left[index])?;
            let (rhs, rhs_oid) = evaluate(&right[index])?;
            Ok((
                lhs,
                rhs,
                FieldComparison::new(lhs_oid.or(rhs_oid), Derivation::None, Derivation::None)?,
            ))
        },
    )
}

/// Compare the operators of two ROW constructors in field order. Each reached pair evaluates its left field before its right and combines their collations independently.
pub fn eval_typed_row_comparison_with_control<T>(
    op: ComparisonOperator,
    left: &[T],
    right: &[T],
    control: &ProductionControl<'_>,
    engine: Option<&dyn EngineHook>,
    state: Option<&EnumComparisonState>,
    mut evaluate: impl FnMut(&T) -> Result<(Produced<Value>, Option<RowExpressionField>)>,
) -> Result<Option<bool>> {
    eval_typed_row_comparison_pairs_with_control(
        op,
        [left.len(), right.len()],
        control,
        engine,
        state,
        |index| Ok([evaluate(&left[index])?, evaluate(&right[index])?]),
    )
}

/// Compare corresponding fields lazily, including fields supplied by a single subquery row.
pub fn eval_typed_row_comparison_pairs_with_control(
    op: ComparisonOperator,
    widths: [usize; 2],
    control: &ProductionControl<'_>,
    engine: Option<&dyn EngineHook>,
    state: Option<&EnumComparisonState>,
    mut evaluate: impl FnMut(usize) -> Result<[(Produced<Value>, Option<RowExpressionField>); 2]>,
) -> Result<Option<bool>> {
    compare_positions(op, widths, control, engine, state, |position| {
        let [(lhs, left), (rhs, right)] = evaluate(position)?;
        let field = FieldComparison::new(
            left.or(right).map(|field| field.field_type.oid),
            left.map_or(Derivation::None, |field| field.derivation),
            right.map_or(Derivation::None, |field| field.derivation),
        )?;
        Ok((lhs, rhs, field))
    })
}

fn compare_positions(
    op: ComparisonOperator,
    widths: [usize; 2],
    control: &ProductionControl<'_>,
    engine: Option<&dyn EngineHook>,
    state: Option<&EnumComparisonState>,
    evaluate: impl FnMut(usize) -> Result<(Produced<Value>, Produced<Value>, FieldComparison)>,
) -> Result<Option<bool>> {
    control.check()?;
    crate::type_resolution::row_comparison::validate_width(widths[0], widths[1], false)?;
    let catalog = engine.map(EngineValueCatalog);
    let catalog = catalog
        .as_ref()
        .map(|catalog| catalog as &dyn SQLValueCatalog);
    let pairs = (0..widths[0]).map(evaluate);
    match op {
        ComparisonOperator::Equal | ComparisonOperator::NotEqual => {
            Ok(equal_fields(pairs, control, catalog, engine)?.map(|equal| {
                if op == ComparisonOperator::Equal {
                    equal
                } else {
                    !equal
                }
            }))
        }
        _ => {
            let order = compare_fields(pairs, Ordering::Equal, control, catalog, state, engine)?;
            super::apply_order(op.binary(), order)
        }
    }
}

pub(super) struct FieldComparison {
    type_oid: Option<u32>,
    collation: Option<u32>,
}

impl FieldComparison {
    fn new(type_oid: Option<u32>, left: Derivation, right: Derivation) -> Result<Self> {
        let selected = left.merge(right)?;
        let collation = match selected {
            Derivation::None => None,
            other => Some(u32::try_from(other.oid()).expect("field comparison collation identity"))
                .filter(|oid| *oid != collations::DEFAULT),
        };
        Ok(Self {
            type_oid,
            collation,
        })
    }
}

pub(super) fn value_pairs<'a>(
    left: &'a RowValue,
    right: &'a RowValue,
    control: &'a ProductionControl<'a>,
    catalog: Option<&'a dyn SQLValueCatalog>,
) -> impl Iterator<Item = Result<(&'a Value, &'a Value, FieldComparison)>> + 'a {
    let lhs_fields = SQLRecordFields::anonymous(left);
    let rhs_fields = SQLRecordFields::anonymous(right);
    left.iter()
        .zip(right)
        .enumerate()
        .map(move |(index, (lhs, rhs))| {
            let collation = |fields: &SQLRecordFields<'_>, oid| -> Result<Derivation> {
                if fields.field_collation_oid(index).is_none()
                    || matches!((lhs, rhs), (Value::Null, _) | (_, Value::Null))
                {
                    return Ok(Derivation::None);
                }
                Ok(fields
                    .comparison_collation(index, oid, catalog, control)?
                    .map_or(Derivation::None, |oid| Derivation::Implicit(i64::from(oid))))
            };
            let left_oid = lhs_fields.field_type_oid(index);
            let right_oid = rhs_fields.field_type_oid(index);
            let field = FieldComparison::new(
                left_oid.or(right_oid),
                collation(&lhs_fields, left_oid)?,
                collation(&rhs_fields, right_oid)?,
            )?;
            Ok((lhs, rhs, field))
        })
}

pub(super) fn equal_fields<V: Deref<Target = Value>>(
    pairs: impl Iterator<Item = Result<(V, V, FieldComparison)>>,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
    engine: Option<&dyn EngineHook>,
) -> Result<Option<bool>> {
    let mut unknown = false;
    for pair in pairs {
        let (lhs, rhs, field) = pair?;
        let (left, right) = (&*lhs, &*rhs);
        let equal = if matches!((left, right), (Value::Null, _) | (_, Value::Null)) {
            None
        } else if let Some(oid) = field.collation {
            Some(super::equal_typed_values_with_catalog_and_collation(
                left, right, oid, control, enums,
            )?)
        } else if let Some(order) =
            compare_declared_range(left, right, field.type_oid, control, enums)?
        {
            Some(order.is_eq())
        } else if matches!((left, right), (Value::Row(_), Value::Row(_))) {
            Some(equal_values(
                left,
                right,
                control,
                enums,
                false,
                Some(collations::DEFAULT),
            )?)
        } else {
            values_equal_nullable_with_catalog(left, right, control, enums, engine)?
        };
        match equal {
            Some(false) => return Ok(Some(false)),
            Some(true) => {}
            None => unknown = true,
        }
    }
    Ok((!unknown).then_some(true))
}

pub(super) fn compare_fields<V: Deref<Target = Value>>(
    pairs: impl Iterator<Item = Result<(V, V, FieldComparison)>>,
    when_equal: Ordering,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
    state: Option<&EnumComparisonState>,
    engine: Option<&dyn EngineHook>,
) -> Result<Option<Ordering>> {
    for (index, pair) in pairs.enumerate() {
        let (lhs, rhs, field) = pair?;
        let (left, right) = (&*lhs, &*rhs);
        let order = if matches!((left, right), (Value::Null, _) | (_, Value::Null)) {
            None
        } else if let Some(oid) = field.collation {
            Some(super::compare_typed_values_with_catalog_and_collation(
                left, right, oid, control, enums,
            )?)
        } else if let Some(order) =
            compare_declared_range(left, right, field.type_oid, control, enums)?
        {
            Some(order)
        } else if matches!((left, right), (Value::Row(_), Value::Row(_))) {
            Some(compare_typed_values_with_catalog(
                left, right, control, enums,
            )?)
        } else {
            let field = if matches!(left, Value::Enum(_) | Value::Datum(_)) {
                state.map(|state| state.field(index))
            } else {
                None
            };
            compare_nullable_with_catalog(left, right, control, enums, field.as_deref(), engine)?
        };
        if order != Some(Ordering::Equal) {
            return Ok(order);
        }
    }
    Ok(Some(when_equal))
}
