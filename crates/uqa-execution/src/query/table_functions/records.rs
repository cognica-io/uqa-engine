//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Positional row construction for catalog records and operator-join tuples.

use super::{ResultColumns, RetainedTableFunctionRows, TableFunctionRows};
use uqa_core::Value;
use uqa_sql::{semantics::doc_id_value, SQLError};

pub(super) fn singleton_record_rows(
    value: Value,
    name: &str,
    names: ResultColumns<'_>,
) -> Result<RetainedTableFunctionRows, SQLError> {
    let columns = names.builtin(name)?;
    let width = columns.len() - usize::from(names.ordinality);
    let values = match value {
        Value::Null => vec![Value::Null; width],
        Value::Record(fields) if fields.len() == width => fields.into_values(),
        Value::Record(fields) => {
            return Err(SQLError::Internal(format!(
                "sequence introspection returned {} fields for {width} columns",
                fields.len(),
            )));
        }
        value => {
            return Err(SQLError::Internal(format!(
                "sequence introspection returned non-record value {value:?}"
            )));
        }
    };
    Ok(TableFunctionRows::materialized(columns, vec![values]))
}

pub(super) fn operator_join_rows(
    tuples: uqa_core::GeneralizedPostingList,
    columns: uqa_core::memory::Produced<Vec<String>>,
) -> Result<RetainedTableFunctionRows, SQLError> {
    let mut rows = Vec::with_capacity(tuples.len());
    for tuple in tuples.entries() {
        let [left_doc_id, right_doc_id] = tuple.doc_ids.as_slice() else {
            return Err(SQLError::Internal(format!(
                "operator join produced a {}-element tuple; SQL table joins require pairs",
                tuple.doc_ids.len()
            )));
        };
        rows.push(vec![
            doc_id_value(*left_doc_id)?,
            doc_id_value(*right_doc_id)?,
            tuple
                .payload
                .fields
                .get("_score")
                .cloned()
                .unwrap_or(Value::Null),
        ]);
    }
    Ok(TableFunctionRows::materialized(columns, rows))
}
