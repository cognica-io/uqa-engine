//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL NULL and row comparison rules share the native controlled value owners.

use super::super::enums::{EnumComparisonState, EnumLabelCatalog};
use super::{BinaryOp, Result, SQLError, Value};
use std::cmp::Ordering;
use std::ops::ControlFlow;
use uqa_core::memory::ProductionControl;

mod eligibility;
pub use eligibility::{value_comparison_can_fail, value_comparison_can_fail_from};
mod collations;
pub use collations::{
    compare_typed_values_with_catalog_and_collation, equal_typed_values_with_catalog_and_collation,
};
mod image;
mod records;
mod rows;
pub use rows::{
    eval_row_comparison_with_control, eval_typed_row_comparison_pairs_with_control,
    eval_typed_row_comparison_with_control,
};
mod support;
mod temporal;
pub use image::{compare_record_images_with_catalog, visit_record_image_fields_with_catalog};
pub(in crate::expr) use support::{require_array_element_support, ComparisonSupport};

#[cfg(test)]
pub(in crate::expr) fn eval_comparison_op(op: BinaryOp, l: &Value, r: &Value) -> Result<Value> {
    Ok(eval_comparison_truth(op, l, r)?
        .map(Value::Bool)
        .unwrap_or(Value::Null))
}

/// Compare two values without allocating an intermediate [`Value::Bool`]. `None` represents SQL UNKNOWN, including an undecided anonymous row comparison.
#[inline]
pub fn eval_comparison_truth(op: BinaryOp, l: &Value, r: &Value) -> Result<Option<bool>> {
    eval_comparison_truth_with_control(op, l, r, &ProductionControl::uncontrolled())
}

/// Evaluate the same three-valued comparison while admitting the native numeric, JSONB and array comparison workspace to the caller's allowance.
pub fn eval_comparison_truth_with_control(
    op: BinaryOp,
    l: &Value,
    r: &Value,
    control: &ProductionControl<'_>,
) -> Result<Option<bool>> {
    eval_comparison_truth_with_context(op, l, r, control, None, None, None)
}

/// Borrow physical type metadata from scalar hooks even when the embedder provides no enum capability.
pub fn eval_comparison_truth_with_engine(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    engine: Option<&dyn crate::expr::EngineHook>,
    state: Option<&EnumComparisonState>,
) -> Result<Option<bool>> {
    eval_comparison_truth_with_deferred_state(op, left, right, control, engine, || state)
}

/// Compare complete SQL values selected by a consumer such as CASE, NULLIF or ANY. Anonymous record carriers retain record operators; three-valued ROW constructor comparison is selected separately by expression syntax.
pub fn eval_value_comparison_truth_with_engine(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    engine: Option<&dyn crate::expr::EngineHook>,
    state: Option<&EnumComparisonState>,
) -> Result<Option<bool>> {
    if matches!((left, right), (Value::Row(_), Value::Row(_))) {
        eval_record_comparison_truth_with_engine(op, left, right, control, engine)
    } else {
        eval_comparison_truth_with_engine(op, left, right, control, engine, state)
    }
}

/// Compare a simple CASE's evaluated base and reached WHEN operand. The expressions retain the collation coercibility that their scalar values cannot represent.
pub fn case_values_match(
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    engine: Option<&dyn crate::expr::EngineHook>,
    state: Option<&EnumComparisonState>,
    fields: impl FnOnce() -> Result<[Option<crate::type_resolution::RowExpressionField>; 2]>,
) -> Result<bool> {
    control.check()?;
    if let ControlFlow::Break(order) = primitive_order(left, right) {
        return Ok(order.is_some_and(Ordering::is_eq));
    }
    let [base, arm] = fields()?.map(|field| {
        field.map_or(
            crate::catalog::collations::derivation::Derivation::None,
            |field| field.derivation,
        )
    });
    let op = BinaryOp::Equal.with_input_collation(base.case_comparison(arm)?);
    Ok(
        eval_value_comparison_truth_with_engine(op, left, right, control, engine, state)?
            == Some(true),
    )
}

/// Compare record operands selected by SQL syntax. A record-valued column, cast or parameter retains record field operators even when its carrier is an anonymous `Row`; only two uncast ROW constructors select three-valued row comparison.
pub fn eval_record_comparison_truth_with_engine(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    engine: Option<&dyn crate::expr::EngineHook>,
) -> Result<Option<bool>> {
    control.check()?;
    if matches!(left, Value::Null) || matches!(right, Value::Null) {
        return Ok(None);
    }
    let catalog = engine.map(crate::expr::EngineValueCatalog);
    let catalog = catalog
        .as_ref()
        .map(|catalog| catalog as &dyn crate::expr::SQLValueCatalog);
    eval_selected_comparison(op, left, right, control, catalog)
}

fn eval_selected_comparison(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
) -> Result<Option<bool>> {
    let collation = match op {
        BinaryOp::Compare { collation, .. } => collation.oid(),
        _ => collations::DEFAULT,
    };
    let op = op.uncollated();
    if matches!(op, BinaryOp::Equal | BinaryOp::NotEqual) {
        let equal = equal_typed_values_with_catalog_and_collation(
            left, right, collation, control, catalog,
        )?;
        return Ok(Some(if op == BinaryOp::Equal { equal } else { !equal }));
    }
    let order =
        compare_typed_values_with_catalog_and_collation(left, right, collation, control, catalog)?;
    apply_order(op, Some(order))
}

fn apply_order(op: BinaryOp, order: Option<Ordering>) -> Result<Option<bool>> {
    let comparison = op.comparison().ok_or_else(|| {
        SQLError::Internal(format!(
            "non-comparison operator {op:?} reached comparison evaluation"
        ))
    })?;
    Ok(order.map(|order| comparison.accepts(order)))
}

/// Primitive scalar comparisons need no catalog or private enum call state. Resolve that state only when the evaluated carriers require the general comparison path; operand evaluation and its SQL ordering remain the caller's responsibility.
#[inline]
pub fn eval_comparison_truth_with_deferred_state<'a>(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    engine: Option<&dyn crate::expr::EngineHook>,
    state: impl FnOnce() -> Option<&'a EnumComparisonState>,
) -> Result<Option<bool>> {
    control.check()?;
    if let ControlFlow::Break(order) = primitive_order(left, right) {
        return apply_order(op, order);
    }
    let catalog = engine.map(crate::expr::value_catalog::EngineValueCatalog);
    eval_comparison_truth_with_context(
        op,
        left,
        right,
        control,
        engine,
        catalog
            .as_ref()
            .map(|catalog| catalog as &dyn crate::expr::SQLValueCatalog),
        state(),
    )
}

fn primitive_order(left: &Value, right: &Value) -> ControlFlow<Option<Ordering>> {
    match (left, right) {
        (Value::Null, _) | (_, Value::Null) => ControlFlow::Break(None),
        (Value::Int(_), Value::Int(_))
        | (Value::Float(_), Value::Float(_))
        | (Value::Bool(_), Value::Bool(_)) => ControlFlow::Break(Some(left.cmp(right))),
        _ => ControlFlow::Continue(()),
    }
}

/// Observe scalar and nested enums through the caller's catalog, preserving private scalar/row call state, shared type support state and ordinary three-valued rules.
pub fn eval_comparison_truth_with_enum_catalog(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    enums: Option<&dyn super::super::enums::EnumLabelCatalog>,
    state: Option<&super::super::enums::EnumComparisonState>,
) -> Result<Option<bool>> {
    eval_comparison_truth_with_context(op, left, right, control, None, enums, state)
}

fn eval_comparison_truth_with_context(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    engine: Option<&dyn crate::expr::EngineHook>,
    enums: Option<&dyn EnumLabelCatalog>,
    state: Option<&EnumComparisonState>,
) -> Result<Option<bool>> {
    control.check()?;
    if let BinaryOp::Compare { .. } = op {
        if matches!(left, Value::Null) || matches!(right, Value::Null) {
            return Ok(None);
        }
        return eval_selected_comparison(op, left, right, control, enums);
    }
    if matches!(op, BinaryOp::Equal | BinaryOp::NotEqual) {
        return values_equal_nullable_with_catalog(left, right, control, enums, engine)
            .map(|equal| equal.map(|equal| if op == BinaryOp::Equal { equal } else { !equal }));
    }
    if !matches!(
        op,
        BinaryOp::Less | BinaryOp::LessEqual | BinaryOp::Greater | BinaryOp::GreaterEqual
    ) {
        return Err(SQLError::Internal(format!(
            "non-comparison operator {op:?} reached comparison evaluation"
        )));
    }
    let order = compare_nullable_with_catalog(left, right, control, enums, state, engine)?;
    apply_order(op, order)
}

/// Two-valued equality treats SQL UNKNOWN as no match for CASE, NULLIF and membership probes.
#[cfg(test)]
pub(in crate::expr) fn values_equal(a: &Value, b: &Value) -> Result<bool> {
    Ok(values_equal_nullable(a, b)? == Some(true))
}

pub fn values_equal_with_control(
    a: &Value,
    b: &Value,
    control: &ProductionControl<'_>,
) -> Result<bool> {
    Ok(values_equal_nullable_with_control(a, b, control)? == Some(true))
}

#[cfg(test)]
pub(in crate::expr) fn values_equal_nullable(a: &Value, b: &Value) -> Result<Option<bool>> {
    values_equal_nullable_with_control(a, b, &ProductionControl::uncontrolled())
}

pub fn values_equal_nullable_with_control(
    a: &Value,
    b: &Value,
    control: &ProductionControl<'_>,
) -> Result<Option<bool>> {
    values_equal_nullable_with_catalog(a, b, control, None, None)
}

fn values_equal_nullable_with_catalog(
    a: &Value,
    b: &Value,
    control: &ProductionControl<'_>,
    enums: Option<&dyn super::super::enums::EnumLabelCatalog>,
    engine: Option<&dyn crate::expr::EngineHook>,
) -> Result<Option<bool>> {
    control.check()?;
    if let Some(value) = super::super::enums::eval_comparison(BinaryOp::Equal, a, b, enums, None)? {
        return match value {
            Value::Null => Ok(None),
            Value::Bool(value) => Ok(Some(value)),
            _ => unreachable!("equality returns boolean or NULL"),
        };
    }
    if let Some(order) = super::super::datums::compare_jsonb_with_control(a, b, control)? {
        return Ok(Some(order.is_eq()));
    }
    if let Some(order) = compare_physical_range(a, b, control, enums)? {
        return Ok(Some(order.is_eq()));
    }
    let equal = match (a, b) {
        (Value::Null, _) | (_, Value::Null) => None,
        (Value::Extension(left), Value::Extension(right)) => Some(
            support::compare_extension(left, right, enums, control, ComparisonSupport::Equality)?
                .is_eq(),
        ),
        (Value::Datum(datum), _) => {
            return values_equal_nullable_with_catalog(
                &*super::super::datums::read_with_value_catalog_and_control(datum, enums, control)?,
                b,
                control,
                enums,
                engine,
            )
        }
        (_, Value::Datum(datum)) => {
            return values_equal_nullable_with_catalog(
                a,
                &*super::super::datums::read_with_value_catalog_and_control(datum, enums, control)?,
                control,
                enums,
                engine,
            )
        }
        (Value::Temporal(x), Value::Str(y)) | (Value::Str(y), Value::Temporal(x)) => Some(
            x.parse_same_kind_in_order_with_control(
                y,
                crate::expr::transaction_timestamp_or_clock(),
                crate::expr::temporal_date_order(),
                control,
            )?
            .is_some_and(|parsed| x.cmp(&parsed).is_eq()),
        ),
        (Value::Temporal(left), Value::Temporal(right)) => Some(
            temporal::compare(left, right, engine, control)?
                .map_or_else(|| left == right, Ordering::is_eq),
        ),
        (Value::FixedChar(x), Value::Str(y)) | (Value::Str(y), Value::FixedChar(x)) => {
            Some(compare_fixed_text(x, y, control)?.is_eq())
        }
        (Value::Row(xs), Value::Row(ys)) if xs.len() != ys.len() => Some(false),
        (Value::Row(xs), Value::Row(ys)) => rows::equal_fields(
            rows::value_pairs(xs, ys, control, enums),
            control,
            enums,
            engine,
        )?,
        _ => Some(equal_values(
            a,
            b,
            control,
            enums,
            false,
            Some(collations::DEFAULT),
        )?),
    };
    Ok(equal)
}

/// Compare with the existing two-valued selector convention that SQL UNKNOWN sorts as equal.
pub fn compare_with_control(
    a: &Value,
    b: &Value,
    control: &ProductionControl<'_>,
) -> Result<Ordering> {
    Ok(compare_nullable_with_control(a, b, control)?.unwrap_or(Ordering::Equal))
}

pub fn compare_nullable_with_control(
    a: &Value,
    b: &Value,
    control: &ProductionControl<'_>,
) -> Result<Option<Ordering>> {
    compare_nullable_with_catalog(a, b, control, None, None, None)
}

fn compare_nullable_with_catalog(
    a: &Value,
    b: &Value,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
    state: Option<&EnumComparisonState>,
    engine: Option<&dyn crate::expr::EngineHook>,
) -> Result<Option<Ordering>> {
    control.check()?;
    if matches!(a, Value::Null) || matches!(b, Value::Null) {
        return Ok(None);
    }
    if let Some(order) = super::super::enums::comparison_order(a, b, enums, state, false)? {
        return Ok(Some(order));
    }
    if let Some(order) = super::super::datums::compare_jsonb_with_control(a, b, control)? {
        return Ok(Some(order));
    }
    if let Some(order) = compare_physical_range(a, b, control, enums)? {
        return Ok(Some(order));
    }
    match (a, b) {
        (Value::Null, _) | (_, Value::Null) => Ok(None),
        (Value::Extension(left), Value::Extension(right)) => Ok(Some(support::compare_extension(
            left,
            right,
            enums,
            control,
            ComparisonSupport::Ordering,
        )?)),
        (Value::Datum(datum), _) => compare_nullable_with_catalog(
            &*super::super::datums::read_with_value_catalog_and_control(datum, enums, control)?,
            b,
            control,
            enums,
            state,
            engine,
        ),
        (_, Value::Datum(datum)) => compare_nullable_with_catalog(
            a,
            &*super::super::datums::read_with_value_catalog_and_control(datum, enums, control)?,
            control,
            enums,
            state,
            engine,
        ),
        (
            Value::Int(_) | Value::Float(_) | Value::Decimal(_),
            Value::Int(_) | Value::Float(_) | Value::Decimal(_),
        )
        | (Value::Bool(_), Value::Decimal(_))
        | (Value::Decimal(_), Value::Bool(_))
        | (Value::Str(_), Value::Str(_))
        | (Value::FixedChar(_), Value::FixedChar(_))
        | (Value::BitString(_), Value::BitString(_))
        | (Value::TupleIdentifier(_), Value::TupleIdentifier(_))
        | (Value::LogSequenceNumber(_), Value::LogSequenceNumber(_))
        | (Value::JsonB(_), Value::JsonB(_))
        | (Value::Bool(_), Value::Bool(_))
        | (Value::Array(_), Value::Array(_))
        | (Value::LegacyVector(_), Value::LegacyVector(_))
        | (Value::List(_), Value::List(_))
        | (Value::Record(_), Value::Record(_) | Value::Row(_))
        | (Value::Row(_), Value::Record(_))
        | (Value::Enum(_), Value::Enum(_)) => Ok(Some(compare_sql_values(a, b, control, enums)?)),
        (Value::Temporal(left), Value::Temporal(right)) => Ok(Some(
            temporal::compare(left, right, engine, control)?.unwrap_or_else(|| left.cmp(right)),
        )),
        (Value::FixedChar(x), Value::Str(y)) | (Value::Str(x), Value::FixedChar(y)) => {
            Ok(Some(compare_fixed_text(x, y, control)?))
        }
        (Value::Temporal(x), Value::Str(y)) => x
            .parse_same_kind_in_order_with_control(
                y,
                crate::expr::transaction_timestamp_or_clock(),
                crate::expr::temporal_date_order(),
                control,
            )?
            .map(|parsed| Some(x.cmp(&parsed)))
            .ok_or_else(|| SQLError::TypeMismatch(format!("cannot compare {a:?} with {b:?}"))),
        (Value::Str(x), Value::Temporal(y)) => y
            .parse_same_kind_in_order_with_control(
                x,
                crate::expr::transaction_timestamp_or_clock(),
                crate::expr::temporal_date_order(),
                control,
            )?
            .map(|parsed| Some(parsed.cmp(y)))
            .ok_or_else(|| SQLError::TypeMismatch(format!("cannot compare {a:?} with {b:?}"))),
        // Ordering is lexicographic; reaching NULL before a definite comparison leaves it unknown.
        (Value::Row(xs), Value::Row(ys)) => rows::compare_fields(
            rows::value_pairs(xs, ys, control, enums),
            xs.len().cmp(&ys.len()),
            control,
            enums,
            state,
            engine,
        ),
        (lhs, rhs) => Err(SQLError::TypeMismatch(format!(
            "cannot compare {lhs:?} with {rhs:?}"
        ))),
    }
}

fn compare_sql_values(
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Ordering> {
    // Primitive mixed float/integer and float/numeric operators select float8 inputs. Physical keys and already-bound container elements keep their exact carrier order.
    if matches!(
        (left, right),
        (Value::Float(_), Value::Int(_) | Value::Decimal(_))
            | (Value::Int(_) | Value::Decimal(_), Value::Float(_))
    ) {
        let left =
            super::super::cast_value_from_with_control(left, "double precision", None, control)?;
        let right =
            super::super::cast_value_from_with_control(right, "double precision", None, control)?;
        return Ok(left.cmp(&right));
    }
    compare_typed_values_with_catalog(left, right, control, enums)
}

/// Compare already-bound values, preserving type operator failures and total container NULL semantics. Callers supply top-level NULL placement and must apply operator-selected casts first.
pub fn compare_typed_values_with_control(
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
) -> Result<Ordering> {
    compare_typed_values_with_catalog(left, right, control, None)
}

/// Compare one physical ordering key with its private scalar enum call state. Nested array/record fields use the catalog's shared type comparison state.
pub fn compare_typed_values_with_enum_catalog(
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
    state: Option<&EnumComparisonState>,
) -> Result<Ordering> {
    compare_ordered_values_with_collation(
        left,
        right,
        Some(collations::DEFAULT),
        control,
        enums,
        state,
    )
}

pub(super) fn compare_ordered_values_with_collation(
    left: &Value,
    right: &Value,
    collation: Option<u32>,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
    state: Option<&EnumComparisonState>,
) -> Result<Ordering> {
    control.check()?;
    if !matches!(left, Value::Null) && !matches!(right, Value::Null) {
        if let Some(order) =
            super::super::enums::comparison_order(left, right, enums, state, false)?
        {
            return Ok(order);
        }
    }
    compare_typed_values_for_purpose(
        left,
        right,
        control,
        enums,
        EnumKeyOrder::Declaration,
        collation,
    )
}

/// Order internal equality groups by physical enum identity, including nested keys. This ordering is not exposed as SQL ORDER BY and never observes an enum label merely to eliminate duplicates.
pub fn compare_grouping_values_with_enum_catalog(
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Ordering> {
    compare_grouping_values_with_collation(left, right, Some(collations::DEFAULT), control, enums)
}

pub(super) fn compare_grouping_values_with_collation(
    left: &Value,
    right: &Value,
    collation: Option<u32>,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Ordering> {
    compare_typed_values_for_purpose(
        left,
        right,
        control,
        enums,
        EnumKeyOrder::Identity,
        collation,
    )
}

#[derive(Clone, Copy)]
pub(super) enum EnumKeyOrder {
    Declaration,
    Identity,
}

fn enum_key_order(
    left: &Value,
    right: &Value,
    enums: Option<&dyn EnumLabelCatalog>,
    order: EnumKeyOrder,
) -> Result<Option<Ordering>> {
    if matches!(order, EnumKeyOrder::Identity) {
        if let Some(enums) = enums {
            if let (Some(left), Some(right)) = (
                super::super::enums::comparison_identity(enums, left)?,
                super::super::enums::comparison_identity(enums, right)?,
            ) {
                return Ok(Some(left.cmp(&right)));
            }
        }
        return Ok(None);
    }
    super::super::enums::comparison_order(left, right, enums, None, true)
}

fn compare_typed_values_with_catalog(
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
) -> Result<Ordering> {
    compare_typed_values_for_purpose(
        left,
        right,
        control,
        enums,
        EnumKeyOrder::Declaration,
        Some(collations::DEFAULT),
    )
}

fn compare_typed_values_for_purpose(
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
    enum_order: EnumKeyOrder,
    collation: Option<u32>,
) -> Result<Ordering> {
    control.check()?;
    if let Some(order) = super::super::datums::compare_jsonb_with_control(left, right, control)? {
        return Ok(order);
    }
    match (left, right) {
        (Value::Null, Value::Null) => return Ok(Ordering::Equal),
        (Value::Null, _) => return Ok(Ordering::Greater),
        (_, Value::Null) => return Ok(Ordering::Less),
        _ => {}
    }
    if let Some(order) = enum_key_order(left, right, enums, enum_order)? {
        return Ok(order);
    }
    if let Some(order) = compare_physical_range(left, right, control, enums)? {
        return Ok(order);
    }
    match (left, right) {
        (Value::Extension(left), Value::Extension(right)) => {
            return support::compare_extension(
                left,
                right,
                enums,
                control,
                ComparisonSupport::Ordering,
            )
        }
        (Value::Datum(datum), _) => {
            return compare_typed_values_for_purpose(
                &*super::super::datums::read_with_value_catalog_and_control(datum, enums, control)?,
                right,
                control,
                enums,
                enum_order,
                collation,
            )
        }
        (_, Value::Datum(datum)) => {
            return compare_typed_values_for_purpose(
                left,
                &*super::super::datums::read_with_value_catalog_and_control(datum, enums, control)?,
                control,
                enums,
                enum_order,
                collation,
            )
        }
        (Value::Array(left), Value::Array(right)) => {
            return compare_arrays(left, right, control, enums, enum_order, collation);
        }
        (Value::Record(_) | Value::Row(_), Value::Record(_) | Value::Row(_)) => {
            return records::compare_typed(left, right, enums, control, enum_order);
        }
        (Value::List(left), Value::List(right)) => {
            return compare_sequence(
                left.iter(),
                right.iter(),
                control,
                enums,
                enum_order,
                collation,
            );
        }
        (Value::Str(left), Value::Str(right)) => {
            return collations::compare_text(left, right, collation, enum_order, control, enums);
        }
        (Value::FixedChar(left), Value::FixedChar(right)) => {
            let left = uqa_core::fixed_char_comparison_text_with_control(left, control)?;
            let right = uqa_core::fixed_char_comparison_text_with_control(right, control)?;
            return collations::compare_text(left, right, collation, enum_order, control, enums);
        }
        // Enum operators are declared on one enum type; binding coerces every other operand to it.
        (Value::Enum(left), Value::Enum(right)) if left.type_oid() == right.type_oid() => {
            return Ok(left.key().cmp(right.key()));
        }
        (Value::Enum(_), _) | (_, Value::Enum(_)) => {
            return Err(SQLError::Internal(format!(
                "enum comparison reached operands of different types: {} and {}",
                comparison_operand_type(left),
                comparison_operand_type(right)
            )));
        }
        (Value::Json(_), Value::Json(_)) => {
            return Err(ComparisonSupport::Ordering.error("42883", "json".into()));
        }
        _ => {}
    }
    for value in [left, right] {
        if let Value::LegacyVector(vector) = value {
            validate_legacy_vector_comparison(vector)?;
        }
    }
    left.cmp_with_control(right, control).map_err(Into::into)
}

pub(super) fn compare_arrays(
    left: &uqa_core::ArrayValue,
    right: &uqa_core::ArrayValue,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
    enum_order: EnumKeyOrder,
    collation: Option<u32>,
) -> Result<Ordering> {
    let declared = array_declaration(left, right)?;
    require_array_element_support(
        declared,
        enums,
        control,
        ComparisonSupport::Ordering,
        "42883",
    )?;
    let oid = declared.element_type_oid();
    left.cmp_by_with_control(right, control, |left, right, control| {
        if let Some(order) = compare_declared_range(left, right, oid, control, enums)? {
            return Ok(order);
        }
        compare_typed_values_for_purpose(left, right, control, enums, enum_order, collation)
    })
}

fn comparison_operand_type(value: &Value) -> String {
    match value {
        Value::Enum(label) => format!("enum type OID {}", label.type_oid()),
        other => super::super::diagnostics::value_type_name(other).to_owned(),
    }
}

/// Validate the layout required by the `oidvector` scalar equality, ordering and hashing operators. Array operators on `int2vector` permit dimensionless arrays.
pub fn validate_legacy_vector_comparison(vector: &uqa_core::LegacyVectorValue) -> Result<()> {
    if vector.kind() == uqa_core::LegacyVectorKind::Oid && !vector.has_vector_layout() {
        return Err(SQLError::Routine {
            sqlstate: "42804".into(),
            message: "array is not a valid oidvector".into(),
        });
    }
    Ok(())
}

/// Declared SQL keys whose runtime values may require a fallible comparison operator.
pub fn type_comparison_can_fail(ty: &crate::ast::ColumnType) -> bool {
    use crate::ast::ColumnType;
    match ty {
        ColumnType::Base(_)
        | ColumnType::DeclaredRange(_)
        | ColumnType::DeclaredMultirange(_)
        | ColumnType::OidVector
        | ColumnType::Record
        | ColumnType::Composite(_)
        | ColumnType::Array(_) => true,
        ColumnType::Domain { base: element, .. } => type_comparison_can_fail(element),
        _ => false,
    }
}

/// Compare already-bound group/hash keys without enum output. Physical enum
/// identities use the same equality as `enum_eq`, including inside containers.
pub fn equal_typed_values_with_enum_catalog(
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    enums: Option<&dyn super::super::enums::EnumLabelCatalog>,
) -> Result<bool> {
    equal_values(left, right, control, enums, true, Some(collations::DEFAULT))
}

pub(super) fn equal_values(
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    enums: Option<&dyn super::super::enums::EnumLabelCatalog>,
    typed: bool,
    collation: Option<u32>,
) -> Result<bool> {
    control.check()?;
    if let Some(order) = super::super::datums::compare_jsonb_with_control(left, right, control)? {
        return Ok(order.is_eq());
    }
    if matches!(left, Value::Null) || matches!(right, Value::Null) {
        return Ok(matches!((left, right), (Value::Null, Value::Null)));
    }
    if let Some(enums) = enums {
        if let (Some(left), Some(right)) = (
            super::super::enums::comparison_identity(enums, left)?,
            super::super::enums::comparison_identity(enums, right)?,
        ) {
            return Ok(left == right);
        }
    }
    if let Some(order) = compare_physical_range(left, right, control, enums)? {
        return Ok(order.is_eq());
    }
    match (left, right) {
        (Value::Extension(left), Value::Extension(right)) => Ok(support::compare_extension(
            left,
            right,
            enums,
            control,
            ComparisonSupport::Equality,
        )?
        .is_eq()),
        (Value::Datum(datum), _) => equal_values(
            &*super::super::datums::read_with_value_catalog_and_control(datum, enums, control)?,
            right,
            control,
            enums,
            typed,
            collation,
        ),
        (_, Value::Datum(datum)) => equal_values(
            left,
            &*super::super::datums::read_with_value_catalog_and_control(datum, enums, control)?,
            control,
            enums,
            typed,
            collation,
        ),
        (Value::Array(left), Value::Array(right)) => {
            let declared = array_declaration(left, right)?;
            let oid = declared.element_type_oid();
            left.eq_with_operator_selection(
                right,
                control,
                || {
                    require_array_element_support(
                        declared,
                        enums,
                        control,
                        ComparisonSupport::Equality,
                        "42883",
                    )
                },
                |left, right, control| {
                    if let Some(order) = compare_declared_range(left, right, oid, control, enums)? {
                        return Ok(order.is_eq());
                    }
                    equal_values(left, right, control, enums, typed, collation)
                },
            )
        }
        (Value::Record(_) | Value::Row(_), Value::Record(_) | Value::Row(_)) => {
            records::equal_typed(left, right, enums, control, typed)
        }
        (Value::List(left), Value::List(right)) => {
            equal_sequence(left.iter(), right.iter(), control, enums, typed, collation)
        }
        (Value::Str(left), Value::Str(right)) => Ok(collations::compare_text(
            left,
            right,
            collation,
            EnumKeyOrder::Identity,
            control,
            enums,
        )?
        .is_eq()),
        (Value::FixedChar(left), Value::FixedChar(right)) => {
            let left = uqa_core::fixed_char_comparison_text_with_control(left, control)?;
            let right = uqa_core::fixed_char_comparison_text_with_control(right, control)?;
            Ok(collations::compare_text(
                left,
                right,
                collation,
                EnumKeyOrder::Identity,
                control,
                enums,
            )?
            .is_eq())
        }
        (Value::Json(_), Value::Json(_)) => {
            Err(ComparisonSupport::Equality.error("42883", "json".into()))
        }
        _ if typed => Ok(compare_typed_values_with_control(left, right, control)?.is_eq()),
        _ => Ok(compare_sql_values(left, right, control, enums)?.is_eq()),
    }
}

fn compare_physical_range(
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
    catalog: Option<&dyn EnumLabelCatalog>,
) -> Result<Option<Ordering>> {
    use crate::expr::range::RangeComparisonValue;
    if matches!(left, Value::Null) || matches!(right, Value::Null) {
        return Ok(None);
    }
    let oid = match RangeComparisonValue::physical_oid(left, catalog)? {
        Some(oid) => Some(oid),
        None => RangeComparisonValue::physical_oid(right, catalog)?,
    };
    compare_declared_range(left, right, oid, control, catalog)
}

fn compare_declared_range(
    left: &Value,
    right: &Value,
    oid: Option<u32>,
    control: &ProductionControl<'_>,
    catalog: Option<&dyn EnumLabelCatalog>,
) -> Result<Option<Ordering>> {
    let Some(oid) = oid else {
        return Ok(None);
    };
    // Ordinary text retains text order. A range identity comes from the selected record field or array element, never from the spelling of its value.
    if !matches!(
        (left, right),
        (
            Value::Str(_) | Value::Datum(_),
            Value::Str(_) | Value::Datum(_)
        )
    ) {
        return Ok(None);
    }
    use crate::expr::range::RangeComparisonValue;
    let Some(left) = RangeComparisonValue::from_declared_with_control(left, oid, catalog, control)?
    else {
        return Ok(None);
    };
    let right = RangeComparisonValue::from_declared_with_control(right, oid, catalog, control)?
        .ok_or_else(|| {
            SQLError::Internal("selected range identity changed during comparison".into())
        })?;
    left.cmp_with_catalog_and_control(&right, catalog, control)
        .map(Some)
}

pub(in crate::expr) fn array_declaration<'a>(
    left: &'a uqa_core::ArrayValue,
    right: &'a uqa_core::ArrayValue,
) -> Result<&'a uqa_core::ArrayValue> {
    if matches!((left.element_type_oid(), right.element_type_oid()), (Some(left), Some(right)) if left != right)
    {
        return Err(SQLError::Routine {
            sqlstate: "42804".into(),
            message: "cannot compare arrays of different element types".into(),
        });
    }
    Ok(if left.element_type_oid().is_some() {
        left
    } else {
        right
    })
}

fn equal_sequence<'a>(
    mut left: impl Iterator<Item = &'a Value>,
    mut right: impl Iterator<Item = &'a Value>,
    control: &ProductionControl<'_>,
    enums: Option<&dyn super::super::enums::EnumLabelCatalog>,
    typed: bool,
    collation: Option<u32>,
) -> Result<bool> {
    loop {
        control.check()?;
        match (left.next(), right.next()) {
            (Some(left), Some(right))
                if equal_values(left, right, control, enums, typed, collation)? => {}
            (None, None) => return Ok(true),
            _ => return Ok(false),
        }
    }
}

fn compare_sequence<'a>(
    mut left: impl Iterator<Item = &'a Value>,
    mut right: impl Iterator<Item = &'a Value>,
    control: &ProductionControl<'_>,
    enums: Option<&dyn EnumLabelCatalog>,
    enum_order: EnumKeyOrder,
    collation: Option<u32>,
) -> Result<Ordering> {
    loop {
        control.check()?;
        let ordering = match (left.next(), right.next()) {
            (Some(left), Some(right)) => compare_typed_values_for_purpose(
                left, right, control, enums, enum_order, collation,
            )?,
            (Some(_), None) => Ordering::Greater,
            (None, Some(_)) => Ordering::Less,
            (None, None) => return Ok(Ordering::Equal),
        };
        if !ordering.is_eq() {
            return Ok(ordering);
        }
    }
}

fn compare_fixed_text(
    left: &str,
    right: &str,
    control: &ProductionControl<'_>,
) -> Result<Ordering> {
    let left = uqa_core::fixed_char_comparison_text_with_control(left, control)?;
    let right = uqa_core::fixed_char_comparison_text_with_control(right, control)?;
    let left = left.as_bytes();
    let right = right.as_bytes();
    for (left, right) in left.chunks(4096).zip(right.chunks(4096)) {
        control.check()?;
        let ordering = left.cmp(right);
        if !ordering.is_eq() {
            return Ok(ordering);
        }
    }
    control.check()?;
    Ok(left.len().cmp(&right.len()))
}

#[cfg(test)]
mod tests;
