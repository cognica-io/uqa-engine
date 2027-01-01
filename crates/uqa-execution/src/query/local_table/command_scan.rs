//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Command-mutation-overlay table scan merging.

use super::{CandidateCursor, LocalTableRowSource, SQLError};
use crate::query::document_changes::DocumentChanges;
use crate::query::document_projection::{projections_use_tuple_metadata, read_projection};
use crate::storage_errors::storage_error;
use crate::RowSchemaExecution;
use std::collections::BTreeMap;
use uqa_core::DocId;
use uqa_storage::DocumentStore;

#[cfg(test)]
mod tests;

enum CommandScanCandidate {
    Persisted(DocId),
    Overlay(DocId),
}

impl LocalTableRowSource {
    /// Emit the rows at the identities the scan's filter admits: each read from the changes above storage when they hold the identity, otherwise from storage, and only when it exists. Each identity is observed, also when it holds no row, since the filter's result depends on it.
    pub(super) fn next_candidate_physical_rows_batch(
        &mut self,
        max_rows: usize,
    ) -> crate::ExecResult<Vec<crate::PhysicalRow>> {
        if self.candidate_cursor.is_none() {
            let selected = self
                .candidates
                .as_ref()
                .ok_or_else(|| SQLError::Internal("candidate scan has no identities".into()))?;
            let memory = self
                .read_control
                .as_ref()
                .map(|read| {
                    read.production_control()
                        .reserve(size_of::<crate::query::SelectedIdCursor>())
                })
                .transpose()?
                .flatten();
            self.candidate_cursor = Some(CandidateCursor::Selected {
                cursor: Box::new(selected.cursor()),
                _memory: memory,
            });
        }
        let changes = self.command_changes.clone();
        let mut rows = Vec::new();
        while rows.len() < max_rows {
            let count = max_rows - rows.len();
            let page = match self
                .candidate_cursor
                .as_mut()
                .expect("opened candidate cursor")
            {
                CandidateCursor::Selected { cursor, .. } => {
                    cursor.by_ref().take(count).collect::<Result<Vec<_>, _>>()?
                }
                CandidateCursor::Ordered { cursor, .. } => cursor
                    .next_ids(count)
                    .map_err(|error| storage_error("read ordered index", &error))?,
            };
            if page.is_empty() {
                break;
            }
            let mut persisted_ids = Vec::new();
            let mut private_ids = Vec::new();
            for &id in &page {
                self.cancellation.check().map_err(SQLError::from)?;
                self.serializable.observe_row(id)?;
                let changed = changes
                    .as_ref()
                    .map(|changes| changes.change_presence(id))
                    .transpose()
                    .map_err(|error| storage_error("probe a changed document identity", &error))?
                    .flatten();
                match changed {
                    Some(true) => private_ids.push(id),
                    Some(false) => {}
                    None => persisted_ids.push(id),
                }
            }
            let mut persisted = self.persisted_candidates(&persisted_ids)?;
            let mut private = match changes.as_ref() {
                Some(changes) => self.command_projected_rows(changes, &private_ids)?,
                None => BTreeMap::new(),
            };
            let mut observed = self.statistics.page();
            let mut private_ids = private_ids.into_iter().peekable();
            for &id in &page {
                let physical = if let Some(row) = persisted.remove(&id) {
                    row
                } else if private_ids.next_if_eq(&id).is_some() {
                    observed.visit();
                    private
                        .remove(&id)
                        .unwrap_or_else(|| crate::PhysicalRow::nulls(self.columns.len()))
                } else {
                    continue;
                };
                if let Some(predicate) = self.predicate.as_ref() {
                    if !predicate.keep_row(&self.physical_schema.view(&physical))? {
                        continue;
                    }
                }
                rows.push(self.with_lock_identity(physical, id)?);
            }
        }
        Ok(rows)
    }

    pub(super) fn next_command_physical_rows_batch(
        &mut self,
        max_rows: usize,
    ) -> crate::ExecResult<Vec<crate::PhysicalRow>> {
        let Some(changes) = self.command_changes.clone() else {
            return Err(SQLError::Internal("command scan has no mutation overlay".into()).into());
        };
        let mut rows = Vec::with_capacity(max_rows);
        while rows.len() < max_rows {
            self.cancellation.check().map_err(SQLError::from)?;
            let candidates = self.next_command_candidates(max_rows - rows.len(), &changes)?;
            if candidates.is_empty() {
                break;
            }
            let mut persisted_ids = Vec::new();
            let mut private_ids = Vec::new();
            for candidate in &candidates {
                match candidate {
                    CommandScanCandidate::Persisted(id) => persisted_ids.push(*id),
                    CommandScanCandidate::Overlay(id) => private_ids.push(*id),
                }
            }
            let mut persisted =
                self.command_projected_rows(&**self.table.read_documents(), &persisted_ids)?;
            let mut private = self.command_projected_rows(&changes, &private_ids)?;
            let mut observed = self.statistics.page();
            for candidate in candidates {
                observed.visit();
                let (id, physical) = match candidate {
                    CommandScanCandidate::Persisted(id) => (id, persisted.remove(&id)),
                    CommandScanCandidate::Overlay(id) => (id, private.remove(&id)),
                };
                let physical =
                    physical.unwrap_or_else(|| crate::PhysicalRow::nulls(self.columns.len()));
                if let Some(predicate) = self.predicate.as_ref() {
                    if !predicate.keep_row(&self.physical_schema.view(&physical))? {
                        continue;
                    }
                }
                rows.push(self.with_lock_identity(physical, id)?);
            }
        }
        Ok(rows)
    }

    /// Resolve existence and values together when the selected index covers the
    /// page. An index may decline a cold read only before invoking the visitor.
    fn persisted_candidates(
        &self,
        ids: &[DocId],
    ) -> crate::ExecResult<BTreeMap<DocId, crate::PhysicalRow>> {
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        let observation = self
            .candidate_projection
            .as_ref()
            .and_then(|projection| projection.observation.as_ref());
        if let (Some(_), Some(control)) = (&self.candidate_projection, &self.read_control) {
            let fields = self.columns.iter().map(String::as_str).collect::<Vec<_>>();
            let mut rows = BTreeMap::new();
            let visits = self.table.for_each_indexed_fields(
                ids,
                &fields,
                control,
                &mut |id, exists, values| {
                    if exists {
                        rows.insert(
                            id,
                            crate::PhysicalRow::from_values(
                                values.iter().copied().cloned().collect(),
                            ),
                        );
                    }
                    true
                },
            )?;
            if let Some(count) = visits {
                if count != ids.len() {
                    return Err(SQLError::Internal(format!(
                        "index projection visited {count} of {} candidate rows",
                        ids.len()
                    ))
                    .into());
                }
                self.statistics.index_only(rows.len());
                if let Some(observation) = observation {
                    observation.record(true, rows.len())?;
                }
                return Ok(rows);
            }
        }
        let store = self.table.read_documents();
        let mut present = Vec::with_capacity(ids.len());
        for &id in ids {
            self.cancellation.check().map_err(SQLError::from)?;
            if store
                .contains_doc_id(id)
                .map_err(|error| storage_error("probe a named document identity", &error))?
            {
                present.push(id);
            }
        }
        let mut rows = self.command_projected_rows(&**store, &present)?;
        self.statistics.visited(present.len());
        if let Some(observation) = observation {
            observation.record(false, present.len())?;
        }
        // A present row whose projection names no field has no projected values.
        if rows.len() != present.len() {
            for id in present {
                rows.entry(id)
                    .or_insert_with(|| crate::PhysicalRow::nulls(self.columns.len()));
            }
        }
        Ok(rows)
    }

    fn next_command_candidates(
        &mut self,
        limit: usize,
        changes: &DocumentChanges,
    ) -> Result<Vec<CommandScanCandidate>, SQLError> {
        let mut candidates = Vec::with_capacity(limit);
        while candidates.len() < limit {
            self.cancellation.check()?;
            if self.command_base_ids.is_empty() && !self.command_base_exhausted {
                let ids = self
                    .table
                    .read_documents()
                    .next_doc_ids(
                        self.command_base_after,
                        limit.max(crate::DEFAULT_BATCH_SIZE),
                    )
                    .map_err(|error| storage_error("scan command-visible document ids", &error))?;
                if let Some(last) = ids.last().copied() {
                    self.command_base_after = Some(last);
                    self.command_base_ids.extend(ids);
                } else {
                    self.command_base_exhausted = true;
                }
            }
            if self.command_change_page.is_empty() && !self.command_changes_exhausted {
                let page = limit.max(crate::DEFAULT_BATCH_SIZE);
                for change in changes.changes_after(self.command_change_after).take(page) {
                    self.command_change_page.push_back(
                        change.map_err(|error| {
                            storage_error("scan command-visible changes", &error)
                        })?,
                    );
                }
                self.command_changes_exhausted = self.command_change_page.len() < page;
            }
            let next_base = self.command_base_ids.front().copied();
            let next_change = self.command_change_page.front().copied();
            match (next_base, next_change) {
                (Some(base), Some((id, _))) if base < id => {
                    self.command_base_ids.pop_front();
                    candidates.push(CommandScanCandidate::Persisted(base));
                }
                (_, Some((id, present))) => {
                    self.command_change_page.pop_front();
                    if next_base == Some(id) {
                        self.command_base_ids.pop_front();
                    }
                    self.command_change_after = Some(id);
                    if present {
                        candidates.push(CommandScanCandidate::Overlay(id));
                    }
                }
                (Some(base), None) => {
                    self.command_base_ids.pop_front();
                    candidates.push(CommandScanCandidate::Persisted(base));
                }
                (None, None) => break,
            }
        }
        Ok(candidates)
    }

    pub(super) fn command_projected_rows(
        &self,
        source: &dyn DocumentStore,
        ids: &[DocId],
    ) -> Result<BTreeMap<DocId, crate::PhysicalRow>, SQLError> {
        if ids.is_empty() {
            return Ok(BTreeMap::new());
        }
        if self.tuple_header_projection.retains_header() {
            return source
                .get_stored_many(ids)
                .map_err(|error| storage_error("read command-visible tuple headers", &error))?
                .into_iter()
                .map(|(id, mut document)| Ok((id, self.project_stored_document(&mut document)?)))
                .collect();
        }
        let fields = self.columns.iter().map(String::as_str).collect::<Vec<_>>();
        let computed = crate::query::generated::projection_contains_virtual_generated_column(
            &self.column_definitions,
            &self.columns,
        ) || projections_use_tuple_metadata(&self.columns, &self.column_definitions);
        if !computed {
            if let Some(shared) = source
                .get_shared_fields(ids, &fields)
                .map_err(|error| storage_error("read shared command-visible projection", &error))?
            {
                if shared.len() != ids.len() {
                    return Err(SQLError::Internal(format!(
                        "table `{}` returned {} shared command rows for {} document ids",
                        self.table_name,
                        shared.len(),
                        ids.len(),
                    )));
                }
                return Ok(ids
                    .iter()
                    .copied()
                    .zip(shared)
                    .filter_map(|(id, row)| {
                        row.map(|row| (id, crate::PhysicalRow::from_document_row(row)))
                    })
                    .collect());
            }
        }
        let projected = read_projection(
            &self.generated,
            source,
            ids,
            &fields,
            &self.column_definitions,
            self.tuple_headers(),
        )?;
        if computed {
            if let Some(missing) = ids.iter().find(|id| !projected.contains_key(id)) {
                return Err(SQLError::Internal(format!(
                    "table `{}` listed command-visible document {missing} but did not return it",
                    self.table_name,
                )));
            }
        }
        Ok(projected
            .into_iter()
            .map(|(id, values)| (id, crate::PhysicalRow::from_values(values)))
            .collect())
    }
}
