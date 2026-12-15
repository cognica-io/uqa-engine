//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Graph invocation and physical row construction for SQL Cypher table functions.

use std::collections::BTreeMap;

use uqa_core::Value;
use uqa_graph::cypher::{CypherError, ResultRow};
use uqa_sql::{semantics::age_cypher, SQLError, ScalarExpr};
use uqa_storage::StorageBackendResult;

use super::graph_effects::query_is_mutating;

/// Live graph access within the caller's existing statement and transaction boundary.
pub trait CypherTableRuntime {
    fn current_transaction_is_read_only(&self) -> bool;
    fn has_graph(&self, name: &str) -> StorageBackendResult<bool>;
    fn run_cypher(
        &self,
        graph: &str,
        query: &str,
        params: BTreeMap<String, Value>,
    ) -> Result<(Vec<String>, Vec<ResultRow>), CypherError>;
}

pub fn build_rows(
    runtime: &dyn CypherTableRuntime,
    args: &[ScalarExpr],
    evaluated: &[Value],
    column_aliases: &[String],
    column_types: &[String],
) -> Result<Vec<Vec<Value>>, SQLError> {
    build_rows_with_catalog(runtime, args, evaluated, column_aliases, column_types, None)
}

pub(super) fn build_rows_with_catalog(
    runtime: &dyn CypherTableRuntime,
    args: &[ScalarExpr],
    evaluated: &[Value],
    column_aliases: &[String],
    column_types: &[String],
    catalog: Option<&dyn uqa_sql::expr::EngineHook>,
) -> Result<Vec<Vec<Value>>, SQLError> {
    let (graph, query) = age_cypher::analyze_call(args, evaluated, column_aliases)?;
    if runtime.current_transaction_is_read_only() && query_is_mutating(&query)? {
        return Err(SQLError::Routine {
            sqlstate: "25006".into(),
            message: "cannot execute SELECT in a read-only transaction".into(),
        });
    }
    if !runtime
        .has_graph(&graph)
        .map_err(|error| crate::storage_errors::storage_error("read graph catalog", &error))?
    {
        return Err(SQLError::Unsupported(format!(
            "graph \"{graph}\" does not exist"
        )));
    }

    let params = match evaluated.get(2) {
        Some(value) => age_cypher::parameter_map(value)?,
        None => BTreeMap::new(),
    };
    let coercions = column_aliases
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let declared = column_types.get(index).map_or("", String::as_str);
            age_cypher::ColumnCoercion::bind(declared, column, catalog)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let (cypher_columns, cypher_rows) = runtime
        .run_cypher(&graph, &query, params)
        .map_err(cypher_error)?;
    if !cypher_columns.is_empty() && cypher_columns.len() != column_aliases.len() {
        return Err(SQLError::TypeMismatch(
            "return row and column definition list do not match".into(),
        ));
    }

    let mut out = Vec::with_capacity(cypher_rows.len());
    for src in cypher_rows {
        let mut row = Vec::with_capacity(column_aliases.len());
        for (idx, coercion) in coercions.iter().enumerate() {
            let value = cypher_columns
                .get(idx)
                .and_then(|source_col| src.get(source_col))
                .cloned()
                .unwrap_or(Value::Null);
            row.push(coercion.apply(value)?);
        }
        out.push(row);
    }
    Ok(out)
}

pub(super) fn cypher_error(error: CypherError) -> SQLError {
    match error {
        CypherError::Diagnostic(diagnostic) => SQLError::Diagnostic {
            sqlstate: diagnostic.sqlstate.into(),
            message: diagnostic.message,
            detail: diagnostic.detail.map(str::to_owned),
            hint: diagnostic.hint.map(str::to_owned),
        },
        CypherError::MissingLabelRelation(relation) => SQLError::UnknownTable(relation),
        error @ CypherError::Backend(_) => crate::storage_errors::storage_error(
            "cypher",
            &uqa_storage::StorageBackendError::backend("graph", error),
        ),
        CypherError::SerializationFailure(message) => SQLError::Routine {
            sqlstate: "40001".into(),
            message,
        },
        other => SQLError::Unsupported(format!("cypher: {other}")),
    }
}

#[cfg(test)]
mod tests;
