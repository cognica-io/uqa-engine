//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! ANALYZE value and NULL collection.

use super::{
    AnalyzeNullCounts, AnalyzeValues, DocId, DocumentStore, StorageBackendError,
    StorageBackendResult, Value,
};

#[derive(Default)]
pub(super) struct ColumnAnalyzeValues {
    pub retained: Vec<Value>,
    pub omitted: u64,
    pub total_width: u64,
}

impl ColumnAnalyzeValues {
    fn push(
        &mut self,
        value: Value,
        ty: Option<&uqa_sql::ast::ColumnType>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> StorageBackendResult<()> {
        let width = match ty {
            Some(ty) => {
                uqa_sql::catalog::pg_typed_value_storage_width_with_control(&value, ty, control)
            }
            None => uqa_sql::catalog::pg_value_storage_width_with_control(&value, control),
        }
        .map_err(|error| StorageBackendError::backend("ANALYZE width measurement", error))?;
        self.total_width = self.total_width.saturating_add(width);
        if crate::statistics::value_size::accepts(&value) {
            self.retained.push(value);
        } else {
            self.omitted += 1;
        }
        Ok(())
    }

    pub(super) fn extend(&mut self, other: Self) {
        self.retained.extend(other.retained);
        self.omitted += other.omitted;
        self.total_width = self.total_width.saturating_add(other.total_width);
    }
}

pub(super) fn increment_analyze_null(
    counts: &mut AnalyzeNullCounts,
    column: &str,
) -> StorageBackendResult<()> {
    let count = counts.get_mut(column).ok_or_else(|| {
        StorageBackendError::Other(format!(
            "ANALYZE lost the null counter for column `{column}`"
        ))
    })?;
    *count = count
        .checked_add(1)
        .ok_or_else(|| StorageBackendError::Other("ANALYZE null count overflow".into()))?;
    Ok(())
}

pub(super) fn collect_analyze_values(
    snapshot: &dyn DocumentStore,
    doc_ids: &[DocId],
    columns: &[String],
    column_types: &[Option<uqa_sql::ast::ColumnType>],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> StorageBackendResult<(AnalyzeValues, AnalyzeNullCounts)> {
    let mut values = AnalyzeValues::new();
    let mut nulls = AnalyzeNullCounts::new();
    for column in columns {
        values.insert(column.clone(), ColumnAnalyzeValues::default());
        nulls.insert(column.clone(), 0);
    }
    let fields = columns.iter().map(String::as_str).collect::<Vec<_>>();
    let mut failure = None;
    snapshot.for_each_fields_multi(doc_ids, &fields, &mut |_, row| {
        for (idx, (column, value)) in columns.iter().zip(row).enumerate() {
            let ty = column_types.get(idx).and_then(Option::as_ref);
            let result = match value {
                Value::Null => increment_analyze_null(&mut nulls, column),
                value => values
                    .get_mut(column)
                    .ok_or_else(|| {
                        StorageBackendError::Other(format!(
                            "ANALYZE lost the value buffer for column `{column}`"
                        ))
                    })
                    .and_then(|values| values.push(value, ty, control)),
            };
            if let Err(error) = result {
                failure = Some(error);
                return false;
            }
        }
        true
    })?;
    if let Some(error) = failure {
        return Err(error);
    }
    Ok((values, nulls))
}
