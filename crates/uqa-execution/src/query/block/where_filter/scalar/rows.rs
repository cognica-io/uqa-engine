//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reuse selected document projections while merging base and private identities through the shared bounded cursor.

use super::{DocId, SQLError, SourceContext};
use crate::query::block::context::{DocumentFieldReader, QueryDocumentRead};
use crate::query::document_changes::{DocumentChanges, VisibleDocumentIds};
use crate::query::document_projection::missing_candidate;
use crate::query::table_read::TableRead;
use crate::query::SelectedIdCursor;
use crate::serializable::SerializableScan;
use crate::storage_errors::storage_error;
use std::sync::Arc;
use uqa_core::memory::{BudgetedVec, MemoryBudget};
use uqa_core::Value;
use uqa_storage::read_control::StorageReadControl;

pub(super) enum Candidates {
    Heap(SelectedIdCursor),
    /// A key named by the predicate may have no visible row.
    Keys(SelectedIdCursor),
    /// A value index refers to an actual row in the selected snapshot.
    Index(SelectedIdCursor),
}

pub(super) struct ScalarRows<'a> {
    documents: &'a dyn QueryDocumentRead,
    table: &'a str,
    source: Arc<dyn TableRead>,
    changes: DocumentChanges,
    control: StorageReadControl,
    serializable: SerializableScan,
    statistics: crate::cumulative::access::RelationScan,
    candidates: Option<Candidates>,
    after: Option<DocId>,
    page: BudgetedVec<DocId>,
    position: usize,
    columns: &'a [String],
    fields: Option<DocumentFieldReader<'a>>,
    projected: bool,
    metadata: bool,
    table_oid: Option<Value>,
    origin: (Arc<str>, Arc<str>),
}

impl<'a> ScalarRows<'a> {
    #[expect(
        clippy::too_many_arguments,
        reason = "binds the selected row projection and snapshot without exposing an engine"
    )]
    pub(super) fn new<S: Clone + 'static>(
        context: &SourceContext<'a, S>,
        table: &'a str,
        qualifier: &str,
        source: Arc<dyn TableRead>,
        columns: &'a [String],
        projected: bool,
        metadata: bool,
        table_oid: Option<Value>,
        candidates: Option<Candidates>,
        changes: DocumentChanges,
    ) -> Result<Self, SQLError> {
        // Identity and provider decode scratch have a fixed allowance independent of relation cardinality and projected row width.
        let control = StorageReadControl::new(
            &MemoryBudget::new(64 * 1024),
            context.scans.runtime.cancellation,
        );
        let candidates = if candidates.is_none() {
            crate::query::SelectedIds::heap(
                source.as_ref(),
                Some(&changes),
                context.scans.runtime.work_mem_bytes()?,
                context.scans.runtime.cancellation,
            )?
            .map(|ids| Candidates::Heap(ids.cursor()))
        } else {
            candidates
        };
        let access = match &candidates {
            Some(Candidates::Index(ids) | Candidates::Keys(ids)) => ids.scan_source(),
            None | Some(Candidates::Heap(_)) => crate::cumulative::access::ScanSource::Heap,
        };
        Ok(Self {
            statistics: context
                .scans
                .tables
                .scan_statistics(source.as_ref(), access)?,
            documents: context.documents,
            table,
            source,
            changes,
            page: BudgetedVec::new(control.memory()),
            control,
            serializable: SerializableScan::new(context.scans.tables.serializable_read(table)?),
            candidates,
            after: None,
            position: 0,
            columns,
            fields: None,
            projected,
            metadata,
            table_oid,
            origin: (qualifier.into(), table.into()),
        })
    }

    fn next_identity(&mut self) -> Result<Option<DocId>, SQLError> {
        self.control
            .check()
            .map_err(|error| storage_error("read WHERE candidates", &error))?;
        if let Some(candidates) = &mut self.candidates {
            let (cursor, indexed) = match candidates {
                Candidates::Heap(cursor) => {
                    self.serializable.observe_relation()?;
                    return cursor.next().transpose();
                }
                Candidates::Keys(cursor) => (cursor, false),
                Candidates::Index(cursor) => (cursor, true),
            };
            for id in cursor {
                let id = id?;
                self.control
                    .check()
                    .map_err(|error| storage_error("read WHERE indexed candidates", &error))?;
                self.serializable.observe_row(id)?;
                let changed = self
                    .changes
                    .change_presence(id)
                    .map_err(|error| storage_error("read WHERE private identity", &error))?;
                let present = match changed {
                    Some(present) => present,
                    None => self
                        .source
                        .read_documents()
                        .contains_doc_id(id)
                        .map_err(|error| storage_error("read WHERE indexed identity", &error))?,
                };
                if present {
                    return Ok(Some(id));
                }
                if indexed && changed.is_none() {
                    return Err(missing_candidate(self.table, id));
                }
            }
            return Ok(None);
        }
        if self.position == self.page.len() {
            self.serializable.observe_relation()?;
            self.page = VisibleDocumentIds {
                source: self.source.read_documents().as_ref(),
                changes: &self.changes,
                control: &self.control,
            }
            .page(self.after, 128, &self.control, true)
            .map_err(|error| storage_error("read WHERE identity page", &error))?;
            self.after = self.page.last().copied().or(self.after);
            self.position = 0;
        }
        let id = self.page.get(self.position).copied();
        self.position += usize::from(id.is_some());
        Ok(id)
    }

    fn row(&mut self, id: DocId) -> Result<crate::PhysicalRow, SQLError> {
        let mut values = if self.projected {
            if self.columns.is_empty() {
                Vec::new()
            } else {
                let reader = match &mut self.fields {
                    Some(reader) => reader,
                    None => self.fields.insert(
                        self.documents
                            .bind_document_fields(self.table, self.columns)?,
                    ),
                };
                reader(id)?.ok_or_else(|| self.disappeared(id))?
            }
        } else {
            let document = self
                .documents
                .document(self.table, id)?
                .ok_or_else(|| self.disappeared(id))?;
            self.columns
                .iter()
                .map(|name| document.get(name).cloned().unwrap_or(Value::Null))
                .collect()
        };
        if values.len() != self.columns.len() {
            return Err(SQLError::Internal(
                "WHERE projection returned an invalid field count".into(),
            ));
        }
        values.extend(self.table_oid.clone());
        if self.metadata {
            values.push(uqa_sql::semantics::doc_id_value(id)?);
        }
        Ok(crate::PhysicalRow::from_values(values).with_lock_origin(
            crate::RowLockOrigin::from_shared(
                Arc::clone(&self.origin.0),
                Arc::clone(&self.origin.1),
                id,
            ),
        ))
    }

    fn disappeared(&self, id: DocId) -> SQLError {
        if matches!(self.candidates, Some(Candidates::Index(_))) {
            return missing_candidate(self.table, id);
        }
        SQLError::Internal(format!(
            "WHERE scan: document {id} listed by table `{}` disappeared during the statement",
            self.table
        ))
    }
}

impl Iterator for ScalarRows<'_> {
    type Item = crate::ExecResult<crate::PhysicalRow>;
    fn next(&mut self) -> Option<Self::Item> {
        self.statistics.begin();
        match self.next_identity() {
            Ok(Some(id)) => {
                self.statistics.visited(1);
                Some(self.row(id).map_err(Into::into))
            }
            Ok(None) => None,
            Err(error) => Some(Err(error.into())),
        }
    }
}
