//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Projected document filtering, materialization, and aggregate delivery.

use crate::query::shared_rows::{self, SharedPage};
use crate::ExecResult;
use uqa_core::Value;
use uqa_sql::ResultRow;

use super::{ScoredDocumentSource, ScoredEntry};
use crate::batch::TupleSlot;
use uqa_core::DocId;
use uqa_sql::SQLError;

type KeptEntryVisitor<'visitor> =
    dyn FnMut(DocId, &ScoredEntry, &[&str], &[&Value], TupleSlot) -> ExecResult<()> + 'visitor;

impl ScoredDocumentSource {
    /// Feed an unranked scan directly from storage-owned values into a projected aggregate that cannot reenter storage. `Some(true)` means the scan reached EOF, `Some(false)` means another batch remains, and `None` selects the backend-neutral fallback.
    pub(super) fn aggregate_shared_batch(
        &mut self,
        max_rows: usize,
        executor: &mut dyn crate::AggregateExecutor,
    ) -> ExecResult<Option<bool>> {
        if self.lock_origin.is_some() || self.recheck_pinned || self.requires_materialization() {
            return Ok(None);
        }
        let after = match &self.input {
            super::ScoredInputCursor::All { after } => *after,
            super::ScoredInputCursor::Entries(_)
            | super::ScoredInputCursor::Ordered(_)
            | super::ScoredInputCursor::Candidates(_)
            | super::ScoredInputCursor::Captured(_) => return Ok(None),
        };
        if max_rows == 0 {
            return Ok(Some(false));
        }
        self.statistics.begin();
        self.serializable.observe_relation()?;
        let fields = self
            .projected_fields
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        self.index_read_control
            .cancellation()
            .check()
            .map_err(SQLError::from)?;
        let mut page = self.statistics.page();
        let mut last = None;
        let mut aggregate_error = None;
        let mut metadata = self.projected_metadata()?;
        let visited = self
            .table
            .read_documents()
            .for_each_next_fields_borrowed(after, max_rows, &fields, &mut |doc_id, values| {
                page.visit();
                last = Some(doc_id);
                let result = (|| -> ExecResult<()> {
                    if let Some(predicate) = self.predicate.as_ref() {
                        if !predicate.keep(values)? {
                            return Ok(());
                        }
                    }
                    let extras = metadata.for_row(doc_id, 0.0)?;
                    let row = self.projection_properties.row(
                        &self.schema,
                        &self.projected_slots,
                        values,
                        extras,
                    );
                    executor.consume_projected_row(&row)
                })();
                if let Err(error) = result {
                    aggregate_error = Some(error);
                    return false;
                }
                true
            })
            .map_err(|error| -> crate::ExecError {
                SQLError::Internal(format!(
                    "aggregate `{}` borrowed projected documents: {error}",
                    self.table_name
                ))
                .into()
            });
        if let Some(error) = aggregate_error {
            return Err(error);
        }
        let Some(visited) = visited? else {
            return Ok(None);
        };
        let Some(last) = last else {
            return Ok(Some(true));
        };
        let super::ScoredInputCursor::All { after } = &mut self.input else {
            unreachable!("shared aggregate input changed variants")
        };
        *after = Some(last);
        Ok(Some(visited == 0))
    }

    pub(super) fn pull_physical_rows(
        &mut self,
        max_rows: usize,
    ) -> ExecResult<crate::spill::SpillBatchRows> {
        if let Some(rows) = self.next_shared_physical_batch(max_rows)? {
            return Ok(rows);
        }
        if let Some(rows) = self.next_borrowed_physical_batch(max_rows)? {
            return Ok(rows);
        }
        loop {
            let entries = self.next_entries(max_rows)?;
            if entries.is_empty() {
                return Ok(Vec::new().into());
            }
            let reached_end = entries.len() < max_rows;
            let rows = self.materialize_physical_entries(&entries)?;
            if !rows.is_empty() || reached_end {
                return Ok(rows.into());
            }
        }
    }

    fn next_shared_physical_batch(
        &mut self,
        max_rows: usize,
    ) -> ExecResult<Option<crate::spill::SpillBatchRows>> {
        if self.lock_origin.is_some() || self.recheck_pinned || self.requires_materialization() {
            return Ok(None);
        }
        let mut metadata = self.projected_metadata()?;
        let after = match &mut self.input {
            super::ScoredInputCursor::All { after } => after,
            super::ScoredInputCursor::Entries(_)
            | super::ScoredInputCursor::Ordered(_)
            | super::ScoredInputCursor::Candidates(_)
            | super::ScoredInputCursor::Captured(_) => return Ok(None),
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
        let limit = max_rows.min(crate::DEFAULT_BATCH_SIZE);
        let input = SharedPage {
            table: self.table.as_ref(),
            columns: &fields,
            limit,
            prefetch: self.shared_page_rows,
        };
        let mut rows = Vec::new();
        let mut size = None;
        let mut largest_row = 0;
        let mut buffered = false;
        loop {
            self.index_read_control
                .cancellation()
                .check()
                .map_err(SQLError::from)?;
            let mut page = self.statistics.page();
            let visited = input.visit(
                *after,
                |doc_id, input| {
                    // Validate the batch layout only after the provider returns a row.
                    if size.is_none() {
                        size = Some(self.batch_layout.for_schema(&self.schema)?);
                    }
                    page.visit();
                    *after = Some(doc_id);
                    let remaining = input.buffered_rows_remaining();
                    let Some(shared) = shared_rows::select(input, self.predicate.as_ref())? else {
                        return Ok(true);
                    };
                    let row = self.projection_properties.shared_row(
                        &self.projected_slots,
                        &mut metadata,
                        doc_id,
                        self.appended_metadata,
                        shared,
                    )?;
                    let size = size.as_mut().expect("nonempty shared page");
                    let before = size.bytes();
                    size.append(&row)?;
                    largest_row = largest_row.max(size.bytes() - before);
                    if rows.is_empty() {
                        buffered = remaining.is_some();
                        rows.reserve_exact(remaining.unwrap_or(limit).min(
                            shared_rows::page_capacity(self.scan_batch_bytes, largest_row),
                        ));
                    }
                    rows.push(row);
                    Ok(rows.len() < limit && size.bytes() < self.scan_batch_bytes)
                },
                |error| {
                    SQLError::Internal(format!(
                        "scan `{}` shared projected documents: {error}",
                        self.table_name
                    ))
                },
            )?;
            if rows.is_empty() {
                match visited {
                    None => return Ok(None),
                    Some(0) => return Ok(Some(Vec::new().into())),
                    Some(_) => continue,
                }
            }
            // A selective direct scan fills one output batch across input
            // pages. Do not cross a provider's validation boundary.
            let measured = size.as_ref().expect("nonempty shared page");
            if buffered
                || visited != Some(limit)
                || rows.len() == limit
                || measured.bytes() >= self.scan_batch_bytes
            {
                break;
            }
        }
        self.shared_page_rows = shared_rows::page_capacity(self.scan_batch_bytes, largest_row);
        // A spill may retain many batches. Keep only the selected slots on
        // short pages because only those records count toward the byte limit.
        let rows = rows.into_boxed_slice().into_vec();
        Ok(Some(size.expect("nonempty shared page").finish_rows(rows)))
    }

    pub(super) fn materialize_entries(
        &self,
        entries: &[ScoredEntry],
    ) -> ExecResult<Vec<ResultRow>> {
        let mut rows = Vec::with_capacity(entries.len());
        self.for_each_kept_entry(entries, true, &mut |doc_id, entry, fields, values, _| {
            let mut row = fields
                .iter()
                .zip(values)
                .map(|(field, value)| ((*field).to_string(), (*value).clone()))
                .collect::<ResultRow>();
            self.row_metadata(doc_id, entry.score)
                .insert_into(&mut row)?;
            rows.push(row);
            Ok(())
        })?;
        Ok(rows)
    }

    pub(super) fn materialize_physical_entries(
        &self,
        entries: &[ScoredEntry],
    ) -> ExecResult<Vec<crate::PhysicalRow>> {
        if let Some((qualifier, storage_name)) = self.lock_origin.as_ref() {
            return self.materialize_locking_physical_entries(entries, qualifier, storage_name);
        }
        self.materialize_plain_physical_entries(entries)
    }

    fn materialize_plain_physical_entries(
        &self,
        entries: &[ScoredEntry],
    ) -> ExecResult<Vec<crate::PhysicalRow>> {
        let mut rows = Vec::with_capacity(entries.len());
        self.for_each_kept_entry(
            entries,
            true,
            &mut |doc_id, entry, _fields, values, slot| {
                let metadata = self.row_metadata(doc_id, entry.score);
                let extras = [metadata.doc_id()?, metadata.score(), metadata.table_oid()];
                let row = self.projection_properties.row(
                    &self.schema,
                    &self.projected_slots,
                    values,
                    &extras,
                );
                let mut row = crate::PhysicalRow::from_values(row.into_values());
                row.tuple_slot = slot;
                rows.push(self.append_metadata_attributes(row, doc_id, entry.score)?);
                Ok(())
            },
        )?;
        Ok(rows)
    }

    #[inline(never)]
    fn materialize_locking_physical_entries(
        &self,
        entries: &[ScoredEntry],
        qualifier: &crate::RowLockName,
        storage_name: &crate::RowLockName,
    ) -> ExecResult<Vec<crate::PhysicalRow>> {
        let mut rows = Vec::with_capacity(entries.len());
        self.for_each_kept_entry(
            entries,
            true,
            &mut |doc_id, entry, _fields, values, slot| {
                let metadata = self.row_metadata(doc_id, entry.score);
                let extras = [metadata.doc_id()?, metadata.score(), metadata.table_oid()];
                let row = self.projection_properties.row(
                    &self.schema,
                    &self.projected_slots,
                    values,
                    &extras,
                );
                let mut row = crate::PhysicalRow::from_values(row.into_values());
                row.tuple_slot = slot;
                let row = self
                    .append_metadata_attributes(row, doc_id, entry.score)?
                    .with_lock_origin(crate::RowLockOrigin::from_shared(
                        qualifier.clone(),
                        storage_name.clone(),
                        doc_id,
                    ));
                rows.push(row);
                Ok(())
            },
        )?;
        Ok(rows)
    }

    fn for_each_kept_entry(
        &self,
        entries: &[ScoredEntry],
        allow_borrowed: bool,
        visitor: &mut KeptEntryVisitor<'_>,
    ) -> ExecResult<()> {
        if self.recheck_pinned {
            return self.for_each_pinned_entry(entries, visitor);
        }
        self.for_each_snapshot_entry(entries, allow_borrowed, visitor)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "preserves SELECT schema and row identity"
    )]
    fn for_each_snapshot_entry(
        &self,
        entries: &[ScoredEntry],
        allow_borrowed: bool,
        visitor: &mut KeptEntryVisitor<'_>,
    ) -> ExecResult<()> {
        let fields = self
            .projected_fields
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        if fields.is_empty() && self.input_guarantees_presence {
            if let Some(observation) = &self.projection_observation {
                observation.record(true, entries.len())?;
            }
            let mut page = self.statistics.page();
            for entry in entries {
                page.visit();
                if let Some(predicate) = self.predicate.as_ref() {
                    if !predicate.keep(&[])? {
                        continue;
                    }
                }
                visitor(entry.doc_id, entry, &fields, &[], TupleSlot::Virtual)?;
            }
            return Ok(());
        }
        let doc_ids = entries.iter().map(|entry| entry.doc_id).collect::<Vec<_>>();
        let store = self.table.read_documents();
        if self.requires_materialization() {
            if let Some(observation) = &self.projection_observation {
                observation.record(false, entries.len())?;
            }
            let mut page = self.statistics.page();
            let mut documents =
                store
                    .get_stored_many(&doc_ids)
                    .map_err(|error| -> crate::ExecError {
                        SQLError::Internal(format!(
                            "read `{}` generated documents: {error}",
                            self.table_name
                        ))
                        .into()
                    })?;
            for entry in entries {
                page.visit();
                let mut document = documents.remove(&entry.doc_id).ok_or_else(|| {
                    SQLError::Internal(format!(
                        "access path returned document {}, but table `{}` omitted it",
                        entry.doc_id, self.table_name
                    ))
                })?;
                self.visit_stored_entry(entry, &fields, &mut document, visitor)?;
            }
            return Ok(());
        }
        let mut index = 0usize;
        let mut materialization_error = None;
        let mut consume = |doc_id: DocId, exists: bool, values: &[&Value]| {
            if !exists {
                materialization_error = Some(
                    SQLError::Internal(format!(
                        "access path returned document {doc_id}, but table `{}` omitted it",
                        self.table_name
                    ))
                    .into(),
                );
                return false;
            }
            let Some(entry) = entries.get(index) else {
                materialization_error = Some(
                    SQLError::Internal("document projection produced too many rows".into()).into(),
                );
                return false;
            };
            index += 1;
            if entry.doc_id != doc_id || values.len() != fields.len() {
                materialization_error = Some(
                    SQLError::Internal(format!(
                        "document projection for `{}` lost row alignment",
                        self.table_name
                    ))
                    .into(),
                );
                return false;
            }
            if let Some(predicate) = self.predicate.as_ref() {
                match predicate.keep(values) {
                    Ok(true) => {}
                    Ok(false) => return true,
                    Err(error) => {
                        materialization_error = Some(error.into());
                        return false;
                    }
                }
            }
            if let Err(error) = visitor(doc_id, entry, &fields, values, TupleSlot::Virtual) {
                materialization_error = Some(error);
                return false;
            }
            true
        };
        let indexed = if self.index_only {
            self.for_each_indexed_entry(&doc_ids, &fields, allow_borrowed, &mut consume)
        } else {
            Ok(None)
        };
        let index_only = !matches!(indexed, Ok(None));
        let read = match indexed {
            Ok(Some(count)) => Ok(Some(count)),
            Err(error) => Err(error),
            Ok(None) => {
                let borrowed = if allow_borrowed {
                    store.for_each_fields_multi_borrowed(&doc_ids, &fields, &mut consume)
                } else {
                    Ok(None)
                };
                borrowed
                    .and_then(|result| {
                        if let Some(count) = result {
                            Ok(Some(count))
                        } else {
                            store
                                .for_each_fields_multi_ref_with_presence(
                                    &doc_ids,
                                    &fields,
                                    &mut consume,
                                )
                                .map(|()| None)
                        }
                    })
                    .map_err(|error| {
                        SQLError::Internal(format!(
                            "read `{}` projected documents: {error}",
                            self.table_name
                        ))
                    })
            }
        };
        // The callback advances the aligned input before evaluating each
        // predicate. A prefetched suffix has not been visited on failure.
        if let Some(observation) = &self.projection_observation {
            observation.record(index_only, index)?;
        }
        // Materializing by document identity visits a live row even when
        // all its fields come from the column caches. Only the projection
        // diagnostic above distinguishes the physical source of the values.
        self.statistics.visited(index);
        if let Some(error) = materialization_error {
            return Err(error);
        }
        let borrowed_count = read?;
        if borrowed_count.is_some_and(|count| count != index) {
            return Err(SQLError::Internal(
                "borrowed point projection returned an invalid count".into(),
            )
            .into());
        }
        if index != entries.len() {
            return Err(SQLError::Internal(format!(
                "document projection for `{}` visited {index} rows, expected {}",
                self.table_name,
                entries.len()
            ))
            .into());
        }
        Ok(())
    }

    /// Materialize tuples for a pinned tuple-local recheck scan: a changed tuple projects its latest committed image, an unchanged join partner reads the statement snapshot, and a tuple missing from the snapshot is skipped so the recheck drops the candidate naturally.
    #[cold]
    #[inline(never)]
    fn for_each_pinned_entry(
        &self,
        entries: &[ScoredEntry],
        visitor: &mut KeptEntryVisitor<'_>,
    ) -> ExecResult<()> {
        let fields = self
            .projected_fields
            .iter()
            .map(String::as_str)
            .collect::<Vec<_>>();
        let store = self.table.read_documents();
        let mut page = self.statistics.page();
        for entry in entries {
            let mut document = if let Some(document) = self.recheck_documents.get(&entry.doc_id) {
                (**document).clone()
            } else {
                let Some(document) =
                    store
                        .get_stored(entry.doc_id)
                        .map_err(|error| -> crate::ExecError {
                            SQLError::Internal(format!(
                                "read `{}` rows from the pinned command snapshot: {error}",
                                self.table_name
                            ))
                            .into()
                        })?
                else {
                    continue;
                };
                document
            };
            page.visit();
            self.visit_stored_entry(entry, &fields, &mut document, visitor)?;
        }
        Ok(())
    }

    fn visit_stored_entry(
        &self,
        entry: &ScoredEntry,
        fields: &[&str],
        document: &mut uqa_storage::StoredDocument,
        visitor: &mut KeptEntryVisitor<'_>,
    ) -> ExecResult<()> {
        let (values, metadata) = crate::query::document_projection::project_stored_row_image(
            &self.generated,
            document,
            &self.projected_fields,
            &self.column_definitions,
            crate::query::document_projection::TupleHeaders::Live(
                &*self.table,
                &self.index_read_control,
            ),
            self.tuple_header_projection,
        )?;
        let values = values.iter().collect::<Vec<_>>();
        if let Some(predicate) = self.predicate.as_ref() {
            if !predicate.keep(&values)? {
                return Ok(());
            }
        }
        let slot = self
            .tuple_header_projection
            .stored_slot(metadata, self.column_definitions.len());
        visitor(entry.doc_id, entry, fields, &values, slot)
    }

    pub(super) fn aggregate_entries(
        &self,
        entries: &[ScoredEntry],
        executor: &mut dyn crate::AggregateExecutor,
    ) -> ExecResult<()> {
        let allow_borrowed = executor.supports_storage_borrowed_rows();
        let mut metadata = self.projected_metadata()?;
        self.for_each_kept_entry(
            entries,
            allow_borrowed,
            &mut |doc_id, entry, _fields, values, _| {
                let extras = metadata.for_row(doc_id, entry.score)?;
                let row = self.projection_properties.row(
                    &self.schema,
                    &self.projected_slots,
                    values,
                    extras,
                );
                executor.consume_projected_row(&row)
            },
        )
    }
}
