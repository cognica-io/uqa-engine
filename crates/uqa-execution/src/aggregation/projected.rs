//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Column bindings for allocation-free projected group lookup.

use std::hash::BuildHasher;

use crate::{ExecResult, RowSchema, ScalarExpr};
use uqa_core::Value;
use uqa_sql::expr::RowLookup;

pub(super) enum ProjectedGroupColumn {
    Position(usize),
    Text(usize),
}

impl ProjectedGroupColumn {
    pub(super) fn compile(
        expressions: &[ScalarExpr],
        input_schema: &RowSchema,
        types: &[crate::relational::SortKeyType],
    ) -> Option<Vec<Self>> {
        expressions
            .iter()
            .zip(types)
            .map(|(expression, key)| {
                super::projected_input::column_slot(expression, input_schema).map(|position| {
                    if matches!(key.ty, Some(uqa_sql::ast::ColumnType::Text))
                        && key.encoding_collation().is_none()
                    {
                        Self::Text(position)
                    } else {
                        Self::Position(position)
                    }
                })
            })
            .collect()
    }

    #[inline]
    pub(super) fn value<'row, Row: RowLookup>(&self, row: &'row Row) -> Option<&'row Value> {
        match self {
            Self::Position(index) | Self::Text(index) => row.positional_column(*index),
        }
    }
}

pub(super) fn group_hash<S: BuildHasher, Row: RowLookup>(
    columns: &[ProjectedGroupColumn],
    types: &[crate::relational::SortKeyType],
    row: &Row,
    build_hasher: &S,
    enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
) -> ExecResult<u64> {
    crate::distinct::hash_collated_row_with_catalog(
        build_hasher,
        columns
            .iter()
            .zip(types)
            .map(|(column, ty)| (column.value(row), ty.ty.as_ref(), ty.encoding_collation())),
        enums,
    )
}

/// Positions of the two uncollated text keys, resolved once for the input schema.
pub(super) struct TextPair {
    first: usize,
    second: usize,
}

impl TextPair {
    pub(super) fn compile(columns: &[ProjectedGroupColumn]) -> Option<Self> {
        let [ProjectedGroupColumn::Text(first), ProjectedGroupColumn::Text(second)] = columns
        else {
            return None;
        };
        Some(Self {
            first: *first,
            second: *second,
        })
    }

    #[inline]
    pub(super) fn key<Row: RowLookup>(
        &self,
        row: &Row,
        catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
    ) -> Result<Option<u64>, uqa_sql::SQLError> {
        let first = row.positional_column(self.first);
        let second = row.positional_column(self.second);
        // The compact encoder already classifies both inputs. Inspect their
        // storage representation only when that encoder declines the pair.
        if let Some(key) = crate::distinct::compact_text_pair_key(first, second) {
            return Ok(Some(key));
        }
        if matches!(first, Some(Value::Datum(_))) || matches!(second, Some(Value::Datum(_))) {
            return Self::stored_key(first, second, catalog);
        }
        Ok(None)
    }

    fn stored_key(
        first: Option<&Value>,
        second: Option<&Value>,
        catalog: Option<&dyn uqa_sql::expr::SQLValueCatalog>,
    ) -> Result<Option<u64>, uqa_sql::SQLError> {
        let first = super::observation::read(first.unwrap_or(&Value::Null), catalog)?;
        let second = super::observation::read(second.unwrap_or(&Value::Null), catalog)?;
        Ok(crate::distinct::compact_text_pair_key(
            Some(&first),
            Some(&second),
        ))
    }
}

#[inline]
pub(super) fn group_matches<Row: RowLookup>(
    columns: &[ProjectedGroupColumn],
    types: &[crate::relational::SortKeyType],
    key: &[Value],
    row: &Row,
    enums: Option<&dyn uqa_sql::expr::enums::EnumLabelCatalog>,
) -> Result<bool, uqa_sql::SQLError> {
    let null = Value::Null;
    if key.len() != columns.len() {
        return Ok(false);
    }
    for ((stored, column), ty) in key.iter().zip(columns).zip(types) {
        let value = column.value(row);
        let equal = match (column, stored, value) {
            (ProjectedGroupColumn::Text(_), Value::Str(stored), Some(Value::Str(value))) => {
                stored == value
            }
            (ProjectedGroupColumn::Text(_), Value::Null, None | Some(Value::Null)) => true,
            _ => ty.equal(
                stored,
                value.unwrap_or(&null),
                &uqa_core::memory::ProductionControl::uncontrolled(),
                enums,
            )?,
        };
        if !equal {
            return Ok(false);
        }
    }
    Ok(true)
}

pub(super) fn group_key<Row: RowLookup>(
    columns: &[ProjectedGroupColumn],
    row: &Row,
    null: &Value,
) -> Vec<Value> {
    columns
        .iter()
        .map(|column| column.value(row).unwrap_or(null).clone())
        .collect()
}
