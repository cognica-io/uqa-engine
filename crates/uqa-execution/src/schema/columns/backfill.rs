//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Materialize stable defaults once and volatile defaults once per existing row.
use super::ColumnRewriteContext;
use crate::mutation::publication::DocumentVectors as RowUpdateVectors;
use std::collections::BTreeMap;
use uqa_core::Value;
use uqa_sql::{
    assignment::{columns::coerce_to_column_type_from, vectors::index_vectors_for_type},
    ast::{ColumnType, Expr},
    semantics::volatility::VolatilityCatalog,
    FunctionTypeResolver, RowSchema, SQLError,
};
use uqa_storage::StorageBackendResult;
pub trait ColumnBackfillState {
    fn column_type(&self, table: &str, column: &str) -> StorageBackendResult<Option<ColumnType>>;
    fn clear_missing_values(&self, table: &str) -> Result<(), SQLError>;
}
pub struct ColumnBackfillContext<'a> {
    pub rewrite: ColumnRewriteContext<'a>,
    pub memory: &'a dyn crate::query::runtime::QueryMemorySettings,
    pub state: &'a dyn ColumnBackfillState,
    pub volatility: &'a dyn VolatilityCatalog,
    pub input_types: &'a dyn FunctionTypeResolver,
}
impl ColumnBackfillContext<'_> {
    /// Retain the source identity before assigning an added-column default, for
    /// both immediate backfill and a deferred type-rewrite publication.
    pub(crate) fn evaluate_default(
        &self,
        table: &str,
        column: &str,
        expression: Option<&Expr>,
    ) -> Result<Value, SQLError> {
        let (value, source) = expression.map_or(
            Ok((Value::Null, None)),
            |expression| -> Result<_, SQLError> {
                let lowered = uqa_sql::plan::ExpressionPlan::lower(expression.clone());
                let source = uqa_sql::type_resolution::assignment_source_type(
                    &lowered.scalar,
                    &RowSchema::default(),
                    &[],
                    self.input_types,
                )?;
                let value = self.rewrite.expressions.evaluate_bound(expression, &[])?;
                Ok((value, source))
            },
        )?;
        coerce_to_column_type_from(
            self.rewrite.types,
            self.rewrite.columns,
            table,
            column,
            value,
            source.as_ref(),
        )
    }
}
fn ddl_storage_error(action: &str, error: uqa_storage::StorageBackendError) -> SQLError {
    uqa_sql::catalog::errors::storage_error(action, &error)
}
/// An existing row that the added NOT NULL column would leave NULL (`ATRewriteTable`).
fn null_values(table: &str, column: &str) -> SQLError {
    let relation = uqa_core::RelationIdentity::from_legacy_name(table)
        .map_or_else(|_| table.to_string(), |identity| identity.name);
    SQLError::Routine {
        sqlstate: "23502".into(),
        message: format!("column \"{column}\" of relation \"{relation}\" contains null values"),
    }
}
/// Apply the new column's default to rows that existed before `ADD COLUMN`. `PostgreSQL` stores one missing value for a non-volatile default, including on an empty table, while volatile defaults are evaluated independently for every existing row and do not populate `attmissingval`.
pub fn backfill_added_column(
    context: &ColumnBackfillContext<'_>,
    table: &str,
    column: &str,
    default_expr: Option<&uqa_sql::ast::Expr>,
    not_null: bool,
) -> Result<Option<Value>, SQLError> {
    let doc_ids = crate::mutation::candidate_ids::CandidateIds::from_live_heap(
        context.rewrite.reads,
        table,
        context.memory.work_mem_bytes()?,
        context.rewrite.cancellation,
    )?;
    let Some(default_expr) = default_expr else {
        if not_null && !doc_ids.is_empty() {
            return Err(null_values(table, column));
        }
        return Ok(None);
    };
    let column_type = context
        .state
        .column_type(table, column)
        .map_err(|err| ddl_storage_error("ALTER TABLE ADD COLUMN", err))?;
    let lowered = uqa_sql::plan::ExpressionPlan::lower(default_expr.clone());
    let volatile = uqa_sql::semantics::volatility::expr_contains_volatile_function(
        context.volatility,
        &lowered.scalar,
    );
    if volatile {
        for row in doc_ids.read_rows()? {
            let (_, doc_id) = row?;
            let value = context.evaluate_default(table, column, Some(default_expr))?;
            if not_null && value == Value::Null {
                return Err(null_values(table, column));
            }
            let mut vectors: RowUpdateVectors = BTreeMap::new();
            if let Some(ty) = column_type
                .as_ref()
                .filter(|ty| matches!(ty, ColumnType::Vector(_) | ColumnType::Tensor(_)))
            {
                vectors.insert(column.to_string(), index_vectors_for_type(&value, ty)?);
            }
            context.rewrite.writes.update_fields(
                table,
                doc_id,
                BTreeMap::from([(column.to_string(), value)]),
                vectors,
            )?;
        }
        context.state.clear_missing_values(table)?;
        return Ok(None);
    }
    let default_value = context.evaluate_default(table, column, Some(default_expr))?;
    if not_null && default_value == Value::Null && !doc_ids.is_empty() {
        return Err(null_values(table, column));
    }
    let vector_value = match column_type.as_ref() {
        Some(ty) if matches!(ty, ColumnType::Vector(_) | ColumnType::Tensor(_)) => {
            Some(index_vectors_for_type(&default_value, ty)?)
        }
        Some(_) | None => None,
    };
    for row in doc_ids.read_rows()? {
        let (_, doc_id) = row?;
        let mut updates: BTreeMap<String, Value> = BTreeMap::new();
        updates.insert(column.to_string(), default_value.clone());
        let mut vectors: RowUpdateVectors = BTreeMap::new();
        if let Some(v) = vector_value.as_ref() {
            vectors.insert(column.to_string(), v.clone());
        }
        context
            .rewrite
            .writes
            .update_fields(table, doc_id, updates, vectors)?;
    }
    Ok((default_value != Value::Null).then_some(default_value))
}

#[cfg(test)]
mod tests;
