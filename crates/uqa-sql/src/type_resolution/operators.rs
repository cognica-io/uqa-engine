//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::ast::{BinaryOp, ColumnType, FunctionVolatility};
use crate::SQLError;
use uqa_core::memory::{Produced, ProductionControl};

use super::common::{base_type, common_numeric_type, merge_value_types, numeric_rank};

mod btree;
mod catalog;
pub(crate) mod declared;
pub(super) use catalog::binary_overloads;
pub(crate) mod comparison;
pub(super) mod numeric;
mod range_predicates;
mod reference;
mod resolution;
mod volatility;
pub use numeric::{
    numeric_operator_types, numeric_operator_types_with_control, NumericOperatorTypes,
};
pub use reference::BinaryOperatorInput;
pub use resolution::{binary_operator_types, binary_operator_types_with_control};
pub(crate) use resolution::{
    named_binary_operator_types, named_binary_operator_types_with_control,
};
pub use volatility::binary_operator_volatility_with_control;

#[derive(Debug, Clone)]
pub struct UnaryOperatorCatalogEntry {
    pub name: &'static str,
    pub operand_type: ColumnType,
    pub oid: i64,
    pub function_oid: i64,
}

#[must_use]
pub fn unary_operator_by_oid(oid: i64) -> Option<UnaryOperatorCatalogEntry> {
    use crate::catalog::operators::{builtin_operator, OperatorKind};
    let op = builtin_operator(u32::try_from(oid).ok()?)?;
    (op.operator_kind() == OperatorKind::Prefix).then_some(())?;
    Some(UnaryOperatorCatalogEntry {
        name: op.name,
        operand_type: resolution::catalog_type(op.right.catalog_name())?,
        oid,
        function_oid: i64::from(op.function),
    })
}

pub fn unary_minus_catalog_entry(ty: &ColumnType) -> Result<UnaryOperatorCatalogEntry, SQLError> {
    let operand = unary_minus_result_type(ty)?;
    let name = super::canonical_column_type_name(&operand);
    let op = catalog::prefix(BinaryOp::Subtract.sql())
        .find(|op| op.right.catalog_name() == name)
        .ok_or_else(|| SQLError::Internal("missing unary operator identity".into()))?;
    Ok(UnaryOperatorCatalogEntry {
        name: op.name,
        operand_type: operand,
        oid: i64::from(op.oid),
        function_oid: i64::from(op.function),
    })
}

#[derive(Debug, Clone, Copy)]
pub struct BinaryOperatorCatalogEntry {
    pub name: &'static str,
    pub operand_types: [&'static str; 2],
    pub result_type: &'static str,
    pub oid: i64,
    pub function_oid: i64,
}

impl BinaryOperatorCatalogEntry {
    /// Volatility of this exact built-in overload, from `PostgreSQL` 18 `pg_proc`.
    #[must_use]
    pub fn volatility(&self) -> FunctionVolatility {
        let routine = crate::catalog::builtin_routines::bootstrap_routine_by_oid(self.function_oid)
            .expect("bootstrap operator procedure");
        FunctionVolatility::from_catalog_code(routine.volatility)
            .expect("bootstrap procedure volatility")
    }
}

/// Volatility of the selected overload and the coercions its operands require.
/// Unknown literals are converted during analysis and add no runtime cast.
pub fn binary_operator_volatility(
    op: BinaryOp,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
) -> Result<FunctionVolatility, SQLError> {
    binary_operator_volatility_with_control(op, left, right, &ProductionControl::uncontrolled())
}

pub fn binary_operator_by_oid(oid: i64) -> Option<BinaryOperatorCatalogEntry> {
    let (name, left, right, result_type, _, function_oid) = catalog::by_oid(oid)?;
    Some(BinaryOperatorCatalogEntry {
        name,
        operand_types: [left, right],
        result_type,
        oid,
        function_oid,
    })
}

/// Read the identity of the exact overload chosen by the shared operand resolver.
pub fn binary_operator_catalog_entry(
    op: BinaryOp,
    operands: [&ColumnType; 2],
) -> Result<BinaryOperatorCatalogEntry, SQLError> {
    let name = op.sql();
    named_binary_operator_catalog_entry(name, operands)
}

pub(crate) fn named_binary_operator_catalog_entry(
    name: &str,
    operands: [&ColumnType; 2],
) -> Result<BinaryOperatorCatalogEntry, SQLError> {
    volatility::named_binary_operator_catalog_entry_with_control(
        name,
        operands,
        &ProductionControl::uncontrolled(),
    )
}

/// Require the equality semantics used by grouping, duplicate elimination, and set operations. `PostgreSQL` exposes `void` as a result pseudo-type but does not register an equality operator for it.
pub fn require_equality_operator(ty: &ColumnType) -> Result<(), SQLError> {
    comparison::ComparisonSupport::Equality.require(ty, None, &ProductionControl::uncontrolled())
}

/// Resolve grouping equality in the same statement snapshot as the key's type.
pub fn require_equality_operator_with_resolver(
    ty: &ColumnType,
    resolver: &dyn crate::FunctionTypeResolver,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    comparison::ComparisonSupport::Equality.require(ty, Some(resolver), control)
}

/// Require the ordering semantics used by ORDER BY and window ordering.
pub fn require_ordering_operator(ty: &ColumnType) -> Result<(), SQLError> {
    comparison::ComparisonSupport::Ordering.require(ty, None, &ProductionControl::uncontrolled())
}

/// A resjunk key may be resolved during execution. Select its strategy from
/// the same value catalog that evaluates the key.
pub fn require_ordering_operator_with_catalog(
    ty: &ColumnType,
    descending: bool,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let support = comparison::ComparisonSupport::ordering(descending);
    let Some(catalog) = catalog else {
        return support.require(ty, None, control);
    };
    let types = crate::expr::ValueCompositeCatalog(Some(catalog));
    if support.available_for_type(ty, Some(&types), control)? {
        return Ok(());
    }
    support.unavailable(ty, &ty.sql_name())
}

fn equality_operator_available(ty: &ColumnType) -> bool {
    crate::catalog::work::inline(equality_operator_available_with_work(
        ty,
        &ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("ordinary equality support has no resource limit or cancellation")
}

pub(super) async fn equality_operator_available_with_work<W: crate::ast::ColumnTypeInputWork>(
    mut ty: &ColumnType,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<bool, W::Error> {
    loop {
        match ty {
            ColumnType::Array(child) | ColumnType::Domain { base: child, .. } => {
                work.position(control).await?;
                ty = child;
            }
            ty @ ColumnType::Base(_) => {
                use crate::catalog::index::operator_classes as classes;
                return Ok(classes::has_default_btree_operator_class(ty)
                    || classes::has_default_hash_operator_class(ty));
            }
            scalar => {
                return Ok(!matches!(
                    scalar,
                    ColumnType::Shell(_)
                        | ColumnType::Void
                        | ColumnType::Json
                        | ColumnType::Xml
                        | ColumnType::RefCursor
                ))
            }
        }
    }
}

fn ordering_operator_available(ty: &ColumnType) -> bool {
    match base_type(ty) {
        base @ ColumnType::Base(_) => {
            crate::catalog::index::operator_classes::has_default_btree_operator_class(base)
        }
        ColumnType::Shell(_)
        | ColumnType::Void
        | ColumnType::Json
        | ColumnType::Xml
        | ColumnType::RefCursor
        | ColumnType::Xid
        | ColumnType::CommandId
        | ColumnType::ACLItem => false,
        ColumnType::Array(element) => ordering_operator_available(element),
        _ => true,
    }
}

pub(super) fn unary_minus_result_type(ty: &ColumnType) -> Result<ColumnType, SQLError> {
    unary_minus_result_type_with_control(ty, &ProductionControl::uncontrolled()).map(|ty| {
        ty.into_uncontrolled()
            .expect("ordinary unary type has no reservation")
    })
}

pub(super) fn unary_minus_result_type_with_control(
    ty: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Produced<ColumnType>, SQLError> {
    control.check()?;
    match base_type(ty) {
        ty @ (ColumnType::SmallInteger
        | ColumnType::Integer
        | ColumnType::BigInteger
        | ColumnType::Real
        | ColumnType::DoublePrecision
        | ColumnType::Numeric { .. }
        | ColumnType::Interval) => ty.clone_with_control(control).map_err(Into::into),
        other => Err(super::undefined_prefix_operator("-", &other.display_name())),
    }
}

#[doc(hidden)]
pub fn binary_result_type(
    op: BinaryOp,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
) -> Result<Option<ColumnType>, SQLError> {
    binary_result_type_with_control(op, left, right, &ProductionControl::uncontrolled()).map(|ty| {
        ty.map(|ty| {
            ty.into_uncontrolled()
                .expect("ordinary binary result type has no reservation")
        })
    })
}

/// UQA's embedding comparisons are intrinsic and have no `PostgreSQL` operator OID.
pub(super) fn embedding_operand<'a>(
    left: Option<&'a ColumnType>,
    right: Option<&'a ColumnType>,
) -> Option<&'a ColumnType> {
    left.into_iter()
        .chain(right)
        .map(base_type)
        .find(|ty| matches!(ty, ColumnType::Vector(_) | ColumnType::Tensor(_)))
}

fn embedding_comparison_operands<'a>(
    op: BinaryOp,
    left: Option<&'a ColumnType>,
    right: Option<&'a ColumnType>,
    embedding: &'a ColumnType,
) -> Result<Option<[&'a ColumnType; 2]>, SQLError> {
    let available: fn(&ColumnType) -> bool = match op {
        BinaryOp::Equal | BinaryOp::NotEqual => equality_operator_available,
        BinaryOp::Less | BinaryOp::LessEqual | BinaryOp::Greater | BinaryOp::GreaterEqual => {
            ordering_operator_available
        }
        _ => return Ok(None),
    };
    if left.is_some_and(|ty| !available(ty)) || right.is_some_and(|ty| !available(ty)) {
        return Err(undefined_binary_operator(op.sql(), left, right));
    }
    Ok(Some([
        left.map_or(embedding, base_type),
        right.map_or(embedding, base_type),
    ]))
}

/// Apply the shared result-type rules with owned output and controlled temporary operator selection.
#[doc(hidden)]
pub fn binary_result_type_with_control(
    op: BinaryOp,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    control.check()?;
    let Some(embedding) = embedding_operand(left, right) else {
        let selected = named_binary_operator_types_with_control(op.sql(), left, right, control)?;
        if control.budget().is_none() {
            let [_, _, result] = selected
                .into_uncontrolled()
                .expect("ordinary operator types");
            return control.finish(result, None).map(Some).map_err(Into::into);
        }
        return selected[2]
            .clone_with_control(control)
            .map(Some)
            .map_err(Into::into);
    };
    if embedding_comparison_operands(op, left, right, embedding)?.is_some() {
        return control
            .finish(ColumnType::Boolean, control.empty_reservation())
            .map(Some)
            .map_err(Into::into);
    }
    let (Some(left), Some(right)) = (left, right) else {
        return merge_value_types(
            left.map(|ty| ty.clone_with_control(control)).transpose()?,
            right.map(|ty| ty.clone_with_control(control)).transpose()?,
            control,
        );
    };
    let left = base_type(left);
    let right = base_type(right);
    if let Some(ty) = temporal_binary_result_type(op, left, right) {
        return control
            .finish(ty, control.empty_reservation())
            .map(Some)
            .map_err(Into::into);
    }
    if let Some(ty) = common_numeric_type(left, right) {
        if matches!(ty, ColumnType::Real) && left != right {
            return control
                .finish(ColumnType::DoublePrecision, control.empty_reservation())
                .map(Some)
                .map_err(Into::into);
        }
        return control
            .finish(ty, control.empty_reservation())
            .map(Some)
            .map_err(Into::into);
    }
    if matches!(left, ColumnType::JsonB)
        && matches!(op, BinaryOp::Subtract)
        && (right.is_character_string()
            || matches!(right, ColumnType::SmallInteger | ColumnType::Integer)
            || matches!(right, ColumnType::Array(element) if element.is_character_string()))
    {
        return control
            .finish(ColumnType::JsonB, control.empty_reservation())
            .map(Some)
            .map_err(Into::into);
    }
    Err(super::undefined_binary_operator(
        Some(left),
        op.sql(),
        Some(right),
    ))
}

fn undefined_binary_operator(
    name: &str,
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
) -> SQLError {
    super::undefined_binary_operator(left, name, right)
}

fn temporal_binary_result_type(
    op: BinaryOp,
    left: &ColumnType,
    right: &ColumnType,
) -> Option<ColumnType> {
    use ColumnType as T;
    match (left, right, op) {
        (T::Date, T::Date, BinaryOp::Subtract) => Some(T::Integer),
        (T::Date, T::SmallInteger | T::Integer, BinaryOp::Add | BinaryOp::Subtract)
        | (T::SmallInteger | T::Integer, T::Date, BinaryOp::Add) => Some(T::Date),
        (T::Date | T::Timestamp, T::Interval, BinaryOp::Add | BinaryOp::Subtract)
        | (T::Interval, T::Date | T::Timestamp, BinaryOp::Add)
        | (T::Date, T::Time, BinaryOp::Add)
        | (T::Time, T::Date, BinaryOp::Add) => Some(T::Timestamp),
        (T::Date, T::TimeTz, BinaryOp::Add) | (T::TimeTz, T::Date, BinaryOp::Add) => {
            Some(T::TimestampTz)
        }
        (T::TimestampTz, T::Interval, BinaryOp::Add | BinaryOp::Subtract)
        | (T::Interval, T::TimestampTz, BinaryOp::Add) => Some(T::TimestampTz),
        (T::Time, T::Interval, BinaryOp::Add | BinaryOp::Subtract)
        | (T::Interval, T::Time, BinaryOp::Add) => Some(T::Time),
        (T::TimeTz, T::Interval, BinaryOp::Add | BinaryOp::Subtract)
        | (T::Interval, T::TimeTz, BinaryOp::Add) => Some(T::TimeTz),
        (T::Interval, T::Interval, BinaryOp::Add | BinaryOp::Subtract)
        | (T::Time, T::Time, BinaryOp::Subtract)
        | (T::TimeTz, T::TimeTz, BinaryOp::Subtract)
        | (
            T::Date | T::Timestamp | T::TimestampTz,
            T::Date | T::Timestamp | T::TimestampTz,
            BinaryOp::Subtract,
        ) => Some(T::Interval),
        (T::Interval, ty, BinaryOp::Multiply | BinaryOp::Divide) if numeric_rank(ty).is_some() => {
            Some(T::Interval)
        }
        (ty, T::Interval, BinaryOp::Multiply) if numeric_rank(ty).is_some() => Some(T::Interval),
        _ => None,
    }
}

#[cfg(test)]
mod production_tests;
