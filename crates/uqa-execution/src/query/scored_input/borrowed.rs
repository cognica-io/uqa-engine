//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Copy projected rows while an ordered provider cursor holds its storage borrow.

use super::{ScoredDocumentSource, ScoredInputCursor};
use crate::{ExecResult, PhysicalRow};
use uqa_sql::SQLError;

impl ScoredDocumentSource {
    pub(super) fn next_borrowed_physical_batch(
        &mut self,
        max_rows: usize,
    ) -> ExecResult<Option<crate::spill::SpillBatchRows>> {
        if self.lock_origin.is_some() || self.recheck_pinned || self.requires_materialization() {
            return Ok(None);
        }
        let ScoredInputCursor::All { mut after } = self.input else {
            return Ok(None);
        };
        if max_rows == 0 {
            return Ok(Some(Vec::new().into()));
        }
        self.statistics.begin();
        self.serializable.observe_relation()?;
        let fields = self
            .projected_fields
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let mut rows = Vec::with_capacity(max_rows);
        let mut size = self.batch_layout.for_schema(&self.schema)?;
        while rows.len() < max_rows {
            self.index_read_control
                .cancellation()
                .check()
                .map_err(SQLError::from)?;
            // Demand counts output rows. A selective predicate can consume
            // a full storage page before producing even one of them.
            let remaining = if self.predicate.is_some() {
                crate::DEFAULT_BATCH_SIZE
            } else {
                max_rows - rows.len()
            };
            let mut page = self.statistics.page();
            let mut last = None;
            let mut failure = None;
            let visited = self
                .table
                .read_documents()
                .for_each_next_fields_borrowed(after, remaining, &fields, &mut |id, values| {
                    page.visit();
                    last = Some(id);
                    // Only positional evaluation and owned row construction are allowed here: neither can reenter the provider.
                    let result = (|| -> ExecResult<()> {
                        if let Some(predicate) = &self.predicate {
                            if !predicate.keep(values)? {
                                return Ok(());
                            }
                        }
                        let metadata = self.row_metadata(id, 0.0);
                        let extras = [metadata.doc_id()?, metadata.score(), metadata.table_oid()];
                        let row = self.projection_properties.row(
                            &self.schema,
                            &self.projected_slots,
                            values,
                            &extras,
                        );
                        let row = PhysicalRow::from_values(row.into_values());
                        let row = self.append_metadata_attributes(row, id, 0.0)?;
                        size.append(&row)?;
                        rows.push(row);
                        Ok(())
                    })();
                    if let Err(error) = result {
                        failure = Some(error);
                        return false;
                    }
                    rows.len() < max_rows
                        && (rows.is_empty() || size.bytes() < self.scan_batch_bytes)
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
                return Ok((!rows.is_empty()).then(|| size.finish_rows(rows)));
            };
            if let Some(last) = last {
                after = Some(last);
                self.input = ScoredInputCursor::All { after };
            }
            if visited == 0 || (!rows.is_empty() && size.bytes() >= self.scan_batch_bytes) {
                break;
            }
        }
        Ok(Some(size.finish_rows(rows)))
    }
}
