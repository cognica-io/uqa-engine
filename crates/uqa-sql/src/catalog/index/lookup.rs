//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Equality domains and ordinary single-column keys usable by parameterized relation scans.

use crate::ast::{BinaryOp, ColumnDef, ColumnType, IndexKey, TableKeyConstraint};
use crate::catalog::access_methods::{stored_index_method, BTREE};
use crate::{SQLError, ScalarExpr, SubqueryId};
use uqa_core::catalog_index::CatalogIndexRow;

/// A value-index traversal can supply SQL path keys only for columns whose
/// declared order agrees with the stored keys.
pub fn value_index_matches_column_order(column: &ColumnDef) -> bool {
    use crate::catalog::collations::{
        builtin_collation_order, BuiltinCollationOrder, DEFAULT_COLLATION_OID,
    };
    let collation = column.collation_oid.unwrap_or(DEFAULT_COLLATION_OID as u32);
    column.ty.is_integer()
        || matches!(column.ty, ColumnType::Boolean | ColumnType::Bytea)
        || (matches!(column.ty, ColumnType::Text | ColumnType::Varchar(_))
            && matches!(
                builtin_collation_order(collation),
                Some(BuiltinCollationOrder::Bytes)
            ))
}

/// The ordered value cursor omits NULL keys, so only a validated non-null
/// declaration can supply a complete ordered scan.
pub fn supports_ordered_scan(column: &ColumnDef) -> bool {
    column.not_null && column.not_null_validated && value_index_matches_column_order(column)
}

/// Above this many distinct membership keys the scan uses its ordinary spillable membership filter.
pub const MAX_MEMBERSHIP_PROBES: usize = 32;

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum EqualityDomain {
    Integer,
    Text,
    Boolean,
    Bytes,
}

#[derive(Debug, Clone, Copy)]
pub struct LookupColumn {
    pub position: u16,
    pub domain: EqualityDomain,
    pub unique: bool,
}

impl EqualityDomain {
    /// Compare only datums in the native key domain. In particular, distinct
    /// integer keys can compare equal after conversion to floating point.
    pub fn accepts(self, value: &uqa_core::Value) -> bool {
        use uqa_core::Value;
        matches!(
            (self, value),
            (Self::Integer, Value::Int(_))
                | (Self::Text, Value::Str(_))
                | (Self::Boolean, Value::Bool(_))
                | (Self::Bytes, Value::Bytes(_))
        )
    }

    /// A column expression on the other side of an equality can change on
    /// every row even when it is not itself a simple column reference.
    pub fn input_equality(expr: &ScalarExpr) -> Option<(&ScalarExpr, &ScalarExpr)> {
        let ScalarExpr::Binary {
            op: BinaryOp::Equal,
            lhs,
            rhs,
        } = expr
        else {
            return None;
        };
        let fixed =
            |value: &ScalarExpr| value.is_literal() || matches!(value, ScalarExpr::Param(_));
        match (fixed(lhs), fixed(rhs)) {
            (true, false) => Some((rhs, lhs)),
            (false, true) => Some((lhs, rhs)),
            _ => None,
        }
    }

    /// A bound parameter is constant for the scan. Without a value or type
    /// it cannot establish that a unique index bounds the result.
    pub fn accepts_input(
        self,
        operand: &ScalarExpr,
        params: &[crate::SQLParam],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        if let ScalarExpr::Param(number) = operand {
            let param = number.checked_sub(1).and_then(|slot| params.get(slot));
            return Ok(param.is_some_and(|param| {
                param.declared_scalar_type().map_or_else(
                    || {
                        param
                            .scalar_value()
                            .is_some_and(|value| self.accepts(value))
                    },
                    |ty| Self::of(ty, None) == Some(self),
                )
            }));
        }
        Ok(crate::ir::literal_value_with_control(operand, control)?
            .as_deref()
            .is_some_and(|value| self.accepts(value)))
    }

    pub fn of(ty: &ColumnType, collation: Option<u32>) -> Option<Self> {
        match ty {
            ColumnType::SmallInteger | ColumnType::Integer | ColumnType::BigInteger => {
                Some(Self::Integer)
            }
            ColumnType::Text | ColumnType::Varchar(_)
                if collation.is_none_or(|oid| {
                    i64::from(oid) == crate::catalog::collations::DEFAULT_COLLATION_OID
                }) =>
            {
                Some(Self::Text)
            }
            ColumnType::Boolean => Some(Self::Boolean),
            ColumnType::Bytea => Some(Self::Bytes),
            _ => None,
        }
    }
}

/// An index follows its owning key by catalog identity, including after renames.
pub fn owning_key<'a>(
    constraints: &'a [TableKeyConstraint],
    index: &CatalogIndexRow,
    definition: &super::IndexDefinition,
) -> Result<Option<&'a TableKeyConstraint>, SQLError> {
    let Some(owner) = definition.relationships.owning_constraint else {
        return Ok(None);
    };
    constraints
        .iter()
        .find(|key| key.catalog_identity.is_some_and(|id| id.object_id == owner))
        .map(Some)
        .ok_or_else(|| {
            SQLError::Internal(format!(
                "index `{}` has no owning constraint",
                index.relation.qualified_name()
            ))
        })
}

/// A single match requires a valid index with immediate enforcement.
/// Column flags also describe deferred keys and do not prove live uniqueness.
pub fn is_unique_column<'a>(
    table: &str,
    column: &ColumnDef,
    _columns: &[ColumnDef],
    constraints: &[TableKeyConstraint],
    indexes: impl Iterator<Item = &'a CatalogIndexRow>,
) -> Result<bool, SQLError> {
    let field = column.name.as_str();
    for index in indexes.filter(|index| {
        index.table_name == table && stored_index_method(&index.index_type) == Some(&BTREE)
    }) {
        let decode =
            |error| SQLError::Internal(format!("decode stored index for equality lookup: {error}"));
        let definition =
            super::stored::index_definition(index.definition_json.as_deref()).map_err(decode)?;
        if definition.state.valid() && definition.unique && definition.predicate.is_none() {
            let keys = IndexKey::read_stored_uncontrolled(&index.columns_json).map_err(decode)?;
            if matches!(&keys[..], [key] if key.column() == Some(field))
                && owning_key(constraints, index, &definition)?.is_none_or(|owner| {
                    !owner.without_overlaps && !owner.deferrability.is_deferrable()
                })
            {
                return Ok(true);
            }
        }
    }
    Ok(false)
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub enum SubqueryKeys {
    Scalar(SubqueryId),
    Membership(SubqueryId),
}

impl SubqueryKeys {
    /// Select a usable key from the stable conjuncts placed on one relation.
    pub fn find_usable<'a, T>(
        terms: &'a [ScalarExpr],
        control: &uqa_core::memory::ProductionControl<'_>,
        mut bind: impl FnMut(&'a str, Self) -> Result<Option<T>, SQLError>,
    ) -> Result<Option<T>, SQLError> {
        for term in terms {
            control.check()?;
            if let Some((field, keys)) = Self::predicate(term) {
                if let Some(bound) = bind(field, keys)? {
                    return Ok(Some(bound));
                }
            }
        }
        Ok(None)
    }

    pub fn slot(self) -> SubqueryId {
        match self {
            Self::Scalar(id) | Self::Membership(id) => id,
        }
    }

    /// A positive conjunct is necessary for a row to pass the filter. Disjunctions and negations retain their original evaluation.
    pub fn first_in_filter<'a>(
        filter: &'a ScalarExpr,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<(&'a str, Self)>, SQLError> {
        let mut first = None;
        crate::semantics::visit_filter_parts_with_control(filter, control, &mut |part| {
            if first.is_none() {
                first = Self::predicate(part);
            }
            Ok(())
        })?;
        Ok(first)
    }

    pub fn predicate(expression: &ScalarExpr) -> Option<(&str, Self)> {
        let (column, keys) = match expression {
            ScalarExpr::Binary {
                op: BinaryOp::Equal,
                lhs,
                rhs,
            } => match (lookup_operand(lhs), lookup_operand(rhs)) {
                (column, ScalarExpr::ScalarSubquery(id))
                | (ScalarExpr::ScalarSubquery(id), column) => (column, Self::Scalar(*id)),
                _ => return None,
            },
            ScalarExpr::InSubquery {
                expr,
                subquery,
                negated: false,
            } => (lookup_operand(expr), Self::Membership(*subquery)),
            _ => return None,
        };
        match column {
            ScalarExpr::Column(column) | ScalarExpr::QualifiedColumn { column, .. } => {
                Some((column.as_str(), keys))
            }
            _ => None,
        }
    }
}

/// Analysis retains the original implicit collation on scalar subquery results. An explicit or different selection can change equality and cannot drive a physical key.
fn lookup_operand(expr: &ScalarExpr) -> &ScalarExpr {
    match expr {
        ScalarExpr::Collated {
            expr,
            ty,
            collation,
        } if collation
            .implicit_oid()
            .is_some_and(|oid| EqualityDomain::of(ty, Some(oid)) == Some(EqualityDomain::Text)) =>
        {
            expr
        }
        other => other,
    }
}
