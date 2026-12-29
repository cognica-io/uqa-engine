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

/// Live graph access within the caller's existing statement and transaction boundary.
pub trait CypherTableRuntime: Sync {
    fn current_transaction_is_read_only(&self) -> bool;
    fn has_graph(&self, name: &str) -> StorageBackendResult<bool>;
    fn label_kind(
        &self,
        graph: &str,
        label: &str,
    ) -> StorageBackendResult<Option<uqa_graph::LabelKind>>;
    fn declare_label(
        &self,
        graph: &str,
        label: &str,
        kind: uqa_graph::LabelKind,
    ) -> StorageBackendResult<()>;
    fn run_cypher(
        &self,
        graph: &str,
        query: &uqa_graph::cypher::CypherQuery,
        params: &BTreeMap<String, Value>,
        cursor: Option<&mut uqa_graph::cypher::WriteCursor>,
    ) -> Result<(Vec<String>, Vec<ResultRow>), CypherError>;
}

pub fn build_rows(
    runtime: &dyn CypherTableRuntime,
    args: &[ScalarExpr],
    evaluated: &[Value],
    column_aliases: &[String],
    column_types: &[String],
) -> Result<Vec<Vec<Value>>, SQLError> {
    rows(runtime, args, evaluated, column_aliases, column_types, None)?.collect()
}

pub(super) fn rows<'a>(
    runtime: &'a dyn CypherTableRuntime,
    args: &[ScalarExpr],
    evaluated: &[Value],
    column_aliases: &[String],
    column_types: &[String],
    catalog: Option<&dyn uqa_sql::expr::EngineHook>,
) -> Result<impl Iterator<Item = Result<Vec<Value>, SQLError>> + Send + 'a, SQLError> {
    let (graph, query) = age_cypher::analyze_call(args, evaluated, column_aliases)?;
    let query =
        uqa_graph::cypher::parse_cypher(&query).map_err(|error| cypher_error(error.into()))?;
    if runtime.current_transaction_is_read_only() && query.mutates_graph() {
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
    let output = query
        .bind_result(
            |label, kind| {
                runtime
                    .declare_label(&graph, label, kind)
                    .map_err(|error| CypherError::from(uqa_graph::GraphStoreError::from(error)))
            },
            |label, kind| Ok(runtime.label_kind(&graph, label)? == Some(kind)),
        )
        .map_err(cypher_error)?;
    if !output.is_empty() && output.len() != column_aliases.len() {
        return Err(SQLError::TypeMismatch(
            "return row and column definition list do not match".into(),
        ));
    }
    let coercions = column_aliases
        .iter()
        .enumerate()
        .map(|(index, column)| {
            let declared = column_types.get(index).map_or("", String::as_str);
            let source = output
                .get(index)
                .copied()
                .unwrap_or(uqa_core::agtype::CypherResultType::AGType);
            age_cypher::ColumnCoercion::bind_source(source, declared, column, catalog)
        })
        .collect::<Result<Vec<_>, _>>()?;
    let mut cursor = query
        .mutates_graph()
        .then(uqa_graph::cypher::WriteCursor::default);
    let mut columns = Vec::<String>::new();
    let mut rows = Vec::<ResultRow>::new().into_iter();
    let mut exhausted = false;
    Ok(std::iter::from_fn(move || {
        if rows.len() == 0 && !exhausted {
            match runtime.run_cypher(&graph, &query, &params, cursor.as_mut()) {
                Ok((labels, batch)) => {
                    columns = labels;
                    rows = batch.into_iter();
                    exhausted = cursor
                        .as_ref()
                        .is_none_or(uqa_graph::cypher::WriteCursor::exhausted);
                }
                Err(e) => {
                    exhausted = true;
                    return Some(Err(cypher_error(e)));
                }
            }
        }
        let src = rows.next()?;
        Some(
            coercions
                .iter()
                .enumerate()
                .map(|(idx, coercion)| {
                    let value = columns
                        .get(idx)
                        .and_then(|source| src.get(source))
                        .cloned()
                        .unwrap_or(Value::Null);
                    coercion.apply(value)
                })
                .collect(),
        )
    }))
}

pub(super) fn cypher_error(error: CypherError) -> SQLError {
    match error {
        CypherError::Conversion(error) => error.into(),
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
        CypherError::TypeError(message) => SQLError::Routine {
            sqlstate: "22023".into(),
            message,
        },
        CypherError::SerializationFailure(message) => SQLError::Routine {
            sqlstate: "40001".into(),
            message,
        },
        other => SQLError::Unsupported(format!("cypher: {other}")),
    }
}

#[cfg(test)]
mod tests;
