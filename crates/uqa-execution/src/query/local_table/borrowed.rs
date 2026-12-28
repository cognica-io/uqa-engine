//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered persisted scans with pure projection under the storage borrow.

use super::LocalTableRowSource;
use crate::query::shared_rows::{self, SharedPage};
use crate::{ExecResult, PhysicalRow};
use uqa_sql::SQLError;

impl LocalTableRowSource {
    pub(super) fn next_borrowed_physical_rows_batch(
        &mut self,
        max_rows: usize,
    ) -> ExecResult<Option<Vec<PhysicalRow>>> {
        let fields = self.columns.iter().map(String::as_str).collect::<Vec<_>>();
        let mut rows = Vec::with_capacity(max_rows);
        let mut size = self.batch_layout.for_schema(&self.physical_schema)?;
        while rows.len() < max_rows {
            self.cancellation.check().map_err(SQLError::from)?;
            let remaining = max_rows - rows.len();
            let input = SharedPage {
                table: self.table.as_ref(),
                columns: &fields,
                limit: remaining,
                prefetch: self.shared_page_rows,
            };
            let mut after = self.after;
            let mut largest_row = 0;
            let mut page = self.statistics.page();
            let shared = input.visit(
                after,
                |id, input| {
                    page.visit();
                    after = Some(id);
                    let Some(shared) = shared_rows::select(input, self.predicate.as_ref())? else {
                        return Ok(true);
                    };
                    let row =
                        self.with_lock_identity(PhysicalRow::from_document_row(shared), id)?;
                    let before = size.bytes();
                    size.append(&row)?;
                    largest_row = largest_row.max(size.bytes() - before);
                    rows.push(row);
                    Ok(size.bytes() < self.scan_batch_bytes)
                },
                |error| {
                    SQLError::Internal(format!(
                        "scan shared projected fields from `{}`: {error}",
                        self.table_name
                    ))
                },
            );
            drop(page);
            self.after = after;
            if let Some(visited) = shared? {
                if largest_row != 0 {
                    self.shared_page_rows =
                        shared_rows::page_capacity(self.scan_batch_bytes, largest_row);
                }
                if visited == 0 || (!rows.is_empty() && size.bytes() >= self.scan_batch_bytes) {
                    break;
                }
                continue;
            }
            let mut page = self.statistics.page();
            let mut last = None;
            let mut failure = None;
            let visited = self
                .table
                .read_documents()
                .for_each_next_fields_borrowed(self.after, remaining, &fields, &mut |id, values| {
                    page.visit();
                    last = Some(id);
                    let result = (|| -> ExecResult<()> {
                        self.cancellation.check().map_err(SQLError::from)?;
                        if let Some(predicate) = &self.predicate {
                            if !predicate.keep(values)? {
                                return Ok(());
                            }
                        }
                        let row = PhysicalRow::from_values(
                            values.iter().map(|value| (*value).clone()).collect(),
                        );
                        let row = self.with_lock_identity(row, id)?;
                        size.append(&row)?;
                        rows.push(row);
                        Ok(())
                    })();
                    if let Err(error) = result {
                        failure = Some(error);
                        return false;
                    }
                    rows.is_empty() || size.bytes() < self.scan_batch_bytes
                })
                .map_err(|error| {
                    SQLError::Internal(format!(
                        "scan `{}` borrowed projected documents: {error}",
                        self.table_name
                    ))
                });
            if let Some(error) = failure {
                return Err(error);
            }
            let Some(visited) = visited? else {
                return Ok((!rows.is_empty()).then_some(rows));
            };
            if let Some(last) = last {
                self.after = Some(last);
            }
            if visited == 0 || (!rows.is_empty() && size.bytes() >= self.scan_batch_bytes) {
                break;
            }
        }
        Ok(Some(rows))
    }
}
