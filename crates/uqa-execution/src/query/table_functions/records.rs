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
    let values = record_values(value, width)?;
    Ok(TableFunctionRows::materialized(columns, vec![values]))
}

fn record_values(value: Value, width: usize) -> Result<Vec<Value>, SQLError> {
    Ok(match value {
        Value::Null => vec![Value::Null; width],
        Value::Record(fields) if fields.len() == width => fields.into_values(),
        Value::Record(fields) => {
            return Err(SQLError::Internal(format!(
                "catalog function returned {} fields for {width} columns",
                fields.len(),
            )));
        }
        value => {
            return Err(SQLError::Internal(format!(
                "catalog function returned non-record value {value:?}"
            )));
        }
    })
}

pub(super) fn record_row(
    value: uqa_core::memory::Produced<Value>,
    width: usize,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<crate::PhysicalRow, SQLError> {
    let (value, lease) = value.into_parts();
    let values = if matches!(value, Value::Null) {
        let mut row = uqa_core::memory::ProductionVec::new(*control);
        row.reserve(width)?;
        for _ in 0..width {
            row.push_produced(control.copy_value(&Value::Null)?)?;
        }
        row.finish()?
    } else {
        // The record stores values in a contiguous vector. Moving that vector
        // preserves its allocation and the leases for all nested values.
        control.finish(record_values(value, width)?, lease)?
    };
    Ok(crate::PhysicalRow::from_produced_values(values))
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
