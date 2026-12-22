//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Partition key columns as `PostgreSQL` reports them: each key's declared type and the name used by bound coercion errors.

use super::PartitionExpressions;
use crate::ast::{ColumnDef, ColumnType, Expr, PartitionSpec};
use crate::type_resolution::FunctionTypeResolver;
use crate::SQLError;

/// One partition key position.
pub(super) struct KeyColumn {
    /// Column name, or the deparsed key expression, as `transformPartitionBound` names it.
    pub(super) name: String,
    pub(super) expression: bool,
    pub(super) ty: KeyType,
}

pub(super) fn key_columns(
    resolver: &dyn FunctionTypeResolver,
    expressions: &dyn PartitionExpressions,
    spec: &PartitionSpec,
    columns: &[ColumnDef],
) -> Result<Vec<KeyColumn>, SQLError> {
    spec.keys
        .iter()
        .enumerate()
        .map(|(position, key)| {
            let ty = KeyType::select(spec, position, key_type(resolver, key, columns)?)?;
            Ok(match key {
                Expr::Column(name) | Expr::QualifiedColumn { column: name, .. } => KeyColumn {
                    name: name.to_string(),
                    expression: false,
                    ty,
                },
                expression => KeyColumn {
                    name: expressions.expression_text(expression)?,
                    expression: true,
                    ty,
                },
            })
        })
        .collect()
}

/// Declared type of one partition key: a column's type, or the resolved type of a key expression over the partitioned table's columns.
pub fn key_type(
    resolver: &dyn FunctionTypeResolver,
    expression: &Expr,
    columns: &[ColumnDef],
) -> Result<ColumnType, SQLError> {
    if let Expr::Column(name) | Expr::QualifiedColumn { column: name, .. } = expression {
        return columns
            .iter()
            .find(|column| column.name == *name)
            .map(|column| column.ty.clone())
            .ok_or_else(|| SQLError::UnknownColumn(name.to_string()));
    }
    let schema = crate::RowSchema::with_types(
        columns.iter().map(|column| column.name.clone()).collect(),
        columns
            .iter()
            .map(|column| Some(column.ty.clone()))
            .collect(),
    );
    let expression = crate::plan::ExpressionPlan::lower(expression.clone());
    crate::type_resolution::common_context_expression_type(
        &expression.scalar,
        &schema,
        &[],
        Some(resolver),
    )?
    .ok_or_else(|| SQLError::TypeMismatch("cannot determine partition key type".into()))
}

/// The declaration selects a comparison collation independently of the
/// operand's type. Every bound and row comparator consumes the same pair.
#[derive(Clone, Debug)]
pub(super) struct KeyType {
    pub(super) ty: ColumnType,
    pub(super) collation: u32,
}

impl KeyType {
    pub(super) fn select(
        spec: &PartitionSpec,
        position: usize,
        ty: ColumnType,
    ) -> Result<Self, SQLError> {
        // Early HASH declarations used the base datum's bytes for placement
        // even when the catalog projected the domain's own collation.
        let comparison_type = match spec.strategy {
            crate::ast::PartitionStrategy::Hash if spec.collations.is_empty() => {
                crate::type_resolution::base_type(&ty)
            }
            _ => &ty,
        };
        let collation = spec.key_collation(position, comparison_type)?;
        Ok(Self { ty, collation })
    }
}

impl PartitionSpec {
    /// Older declarations project the collation of the declared key type.
    pub fn key_collation(&self, position: usize, ty: &ColumnType) -> Result<u32, SQLError> {
        if self.collations.is_empty() {
            return u32::try_from(crate::catalog::type_metadata::pg_type_collation_oid(ty))
                .map_err(|_| SQLError::Internal("invalid partition type collation".into()));
        }
        self.collations
            .get(position)
            .map(|selected| selected.oid)
            .ok_or_else(|| SQLError::Internal("partition key collation width mismatch".into()))
    }
}

impl std::ops::Deref for KeyType {
    type Target = ColumnType;
    fn deref(&self) -> &ColumnType {
        &self.ty
    }
}
impl std::borrow::Borrow<ColumnType> for KeyType {
    fn borrow(&self) -> &ColumnType {
        &self.ty
    }
}
