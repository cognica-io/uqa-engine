//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! In-memory document storage and borrowed projection scans.

use std::collections::BTreeMap;
use std::ops::Bound::{Excluded, Unbounded};
use std::sync::Arc;

use uqa_core::{memory::BudgetedVec, DocId, Value};

use crate::backend::StorageBackendResult;
use crate::read_control::StorageReadControl;

use super::{
    Document, DocumentMetadata, DocumentStore, SharedDocumentRow, SharedDocumentValues,
    StoredDocument,
};

mod image;
mod layouts;
mod projection;
mod rows;
mod snapshot;

pub use image::MemoryDocumentStoreBuilder;
use layouts::DocumentLayouts;
use projection::ProjectionCache;
use rows::DocumentRows;

#[derive(Debug, Default)]
pub struct MemoryDocumentStore {
    /// Rows and their layout IDs advance together when a shared snapshot is changed.
    state: Arc<MemoryDocumentState>,
    /// A read owner keeps one projection, with mappings only for layouts read.
    projections: ProjectionCache,
    retention: Option<snapshot::Retention>,
}

/// Cloning retains independent row maps and layouts; snapshot APIs share them until a write.
impl Clone for MemoryDocumentStore {
    fn clone(&self) -> Self {
        if self.retention.is_some() {
            return self.shared_snapshot();
        }
        Self {
            state: Arc::new((*self.state).clone()),
            projections: ProjectionCache::default(),
            retention: None,
        }
    }
}

/// A monotone append certifies that scanning the identity map already visits
/// heap positions in order. Deleting any subset preserves that implication.
/// An out-of-order write invalidates the proof for this generation only.
#[derive(Debug, Clone, Copy, Default)]
enum TupleOrder {
    #[default]
    Empty,
    Last(DocId, Option<uqa_core::TupleLocation>),
    Unknown,
}

impl TupleOrder {
    fn observe(&mut self, id: DocId, metadata: DocumentMetadata) {
        if metadata.index_root_offset().is_some() {
            *self = Self::Unknown;
            return;
        }
        let location = metadata.tuple_location();
        *self = match *self {
            Self::Empty => Self::Last(id, location),
            Self::Last(last, prior) if last < id && prior <= location => Self::Last(id, location),
            _ => Self::Unknown,
        };
    }
}

#[derive(Debug, Default)]
struct MemoryDocumentState {
    order: TupleOrder,
    documents: DocumentRows,
    layouts: DocumentLayouts,
    row_payload_bytes: u128,
    retention: crate::retained_memory::RetainedMemory,
    _image_memory: Option<uqa_core::memory::MemoryReservation>,
}

#[derive(Debug, Clone)]
pub(super) struct MemoryDocumentRow {
    layout_id: usize,
    values: SharedDocumentValues,
    metadata: DocumentMetadata,
    payload_bytes: u128,
}

impl MemoryDocumentStore {
    pub fn new() -> Self {
        Self::default()
    }

    fn shared_snapshot(&self) -> Self {
        Self {
            state: Arc::clone(&self.state),
            projections: ProjectionCache::default(),
            retention: self.retention.clone(),
        }
    }

    /// Complete retained footprint of this store and its current row and layout generation.
    pub(crate) fn retained_bytes(&self) -> StorageBackendResult<usize> {
        use uqa_core::memory::MemoryError;
        let bytes =
            usize::try_from(self.state.retained_bytes()).map_err(|_| MemoryError::SizeOverflow)?;
        Ok(bytes
            .checked_add(size_of::<Self>())
            .ok_or(MemoryError::SizeOverflow)?)
    }

    pub fn iter(&self) -> impl Iterator<Item = (DocId, Document)> + '_ {
        self.state
            .documents
            .iter()
            .map(|(doc_id, stored)| (*doc_id, self.materialize_document(stored)))
    }

    fn materialize_document(&self, stored: &MemoryDocumentRow) -> Document {
        self.state.layouts[stored.layout_id]
            .iter()
            .cloned()
            .zip(stored.values.iter().cloned())
            .collect()
    }

    fn materialize_stored_document(&self, stored: &MemoryDocumentRow) -> StoredDocument {
        StoredDocument::with_metadata(self.materialize_document(stored), stored.metadata)
    }

    fn field<'a>(&'a self, stored: &'a MemoryDocumentRow, field: &str) -> Option<&'a Value> {
        let slot = self.state.layouts[stored.layout_id]
            .binary_search_by(|stored| stored.as_str().cmp(field))
            .ok()?;
        stored.values.get(slot)
    }

    fn put_stored_inner(
        &mut self,
        doc_id: DocId,
        document: StoredDocument,
    ) -> StorageBackendResult<()> {
        self.admit_write()?;
        let (document, metadata) = document.into_parts();
        let payload = snapshot::document_payload(&document)?;
        let state = Arc::make_mut(&mut self.state);
        state.retention.invalidate();
        let (layout_id, values) = state.layouts.store(document);
        let payload_bytes = payload
            + size_of::<Vec<Value>>() as u128
            + values.capacity() as u128 * size_of::<Value>() as u128;
        state.row_payload_bytes += payload_bytes;
        state.order.observe(doc_id, metadata);
        if let Some(previous) = state.documents.insert(
            doc_id,
            MemoryDocumentRow {
                layout_id,
                values: SharedDocumentValues::Ordinary(Arc::new(values)),
                metadata,
                payload_bytes,
            },
        ) {
            state.row_payload_bytes -= previous.payload_bytes;
        }
        Ok(())
    }
}

impl DocumentStore for MemoryDocumentStore {
    fn image_document_owner(
        &self,
        id: DocId,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<crate::memory_capture::MemoryImageOwner>> {
        control.check()?;
        self.check_retained_read()?;
        // Replacing either fields or tuple metadata always installs a freshly allocated value vector. Snapshots only clone that vector with the same field layout and metadata.
        Ok(self.state.documents.get(id).map(|row| match &row.values {
            SharedDocumentValues::Ordinary(values) => {
                crate::memory_capture::MemoryImageOwner::from_arc(values)
            }
            SharedDocumentValues::Retained(values) => {
                crate::memory_capture::MemoryImageOwner::from_arc(values)
            }
        }))
    }

    fn image_document_reader<'a>(
        &'a self,
        doc_id: DocId,
        control: &'a StorageReadControl,
    ) -> StorageBackendResult<Option<crate::image_io::ImageReader<'a>>> {
        control.check()?;
        self.check_retained_read()?;
        self.state
            .documents
            .get(doc_id)
            .map(|row| {
                let cursor = super::image::DocumentImageCursor::new(
                    self.state.layouts[row.layout_id]
                        .iter()
                        .map(String::as_str)
                        .zip(row.values.iter()),
                    row.metadata,
                    control,
                );
                crate::image_io::ImageReader::new(cursor, control)?.with_source_control(
                    self.retention.as_ref().map(|retention| &retention.control),
                    control,
                )
            })
            .transpose()
    }

    fn write_image_document(
        &self,
        doc_id: DocId,
        output: &mut dyn std::io::Write,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<u64>> {
        control.check()?;
        crate::image_io::with_retained_control(
            output,
            self.retention.as_ref().map(|retention| &retention.control),
            |output| {
                self.state
                    .documents
                    .get(doc_id)
                    .map(|row| {
                        super::image::write(
                            self.state.layouts[row.layout_id]
                                .iter()
                                .map(String::as_str)
                                .zip(row.values.iter()),
                            row.metadata,
                            output,
                            control,
                        )
                    })
                    .transpose()
            },
        )
    }

    fn put(&mut self, doc_id: DocId, document: Document) -> StorageBackendResult<()> {
        let metadata = self
            .state
            .documents
            .get(doc_id)
            .map_or_else(DocumentMetadata::default, |stored| stored.metadata);
        self.put_stored_inner(doc_id, StoredDocument::with_metadata(document, metadata))
    }

    fn get(&self, doc_id: DocId) -> StorageBackendResult<Option<Document>> {
        self.check_retained_read()?;
        Ok(self
            .state
            .documents
            .get(doc_id)
            .map(|stored| self.materialize_document(stored)))
    }

    fn put_stored(&mut self, doc_id: DocId, document: StoredDocument) -> StorageBackendResult<()> {
        self.put_stored_inner(doc_id, document)
    }

    fn get_stored(&self, doc_id: DocId) -> StorageBackendResult<Option<StoredDocument>> {
        self.check_retained_read()?;
        Ok(self
            .state
            .documents
            .get(doc_id)
            .map(|stored| self.materialize_stored_document(stored)))
    }

    fn get_stored_many_controlled(
        &self,
        ids: &[DocId],
        control: &StorageReadControl,
    ) -> StorageBackendResult<super::RetainedDocumentPage> {
        self.check_retained_read()?;
        control.check()?;
        let mut page = BudgetedVec::new(control.memory());
        page.reserve(ids.len())?;
        for id in ids {
            self.check_retained_read()?;
            control.check()?;
            let row = self
                .state
                .documents
                .get(*id)
                .map(|row| -> StorageBackendResult<_> {
                    let fields = super::controlled_rows::copy_fields(
                        self.state.layouts[row.layout_id]
                            .iter()
                            .map(String::as_str)
                            .zip(row.values.iter()),
                        control,
                    )?;
                    Ok(super::RetainedStoredDocument::with_metadata(
                        fields,
                        row.metadata,
                    ))
                })
                .transpose()?;
            page.push(row)?;
        }
        control.check()?;
        self.check_retained_read()?;
        Ok(page)
    }

    fn get_stored_many(
        &self,
        doc_ids: &[DocId],
    ) -> StorageBackendResult<BTreeMap<DocId, StoredDocument>> {
        self.check_retained_read()?;
        Ok(doc_ids
            .iter()
            .filter_map(|doc_id| {
                self.state
                    .documents
                    .get(*doc_id)
                    .map(|stored| (*doc_id, self.materialize_stored_document(stored)))
            })
            .collect())
    }

    fn ids_follow_tuple_order(&self) -> bool {
        !matches!(self.state.order, TupleOrder::Unknown)
    }

    fn migrate_tuple_location(
        &mut self,
        id: DocId,
        _read: super::TupleMigrationRead,
        cursor: Option<&mut super::TupleLocationCursor>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<super::TupleMigrationRow>> {
        control.check()?;
        let Some(mut metadata) = self.get_metadata(id)? else {
            return Ok(None);
        };
        if let Some(cursor) = cursor.filter(|_| metadata.tuple_location().is_none()) {
            self.admit_write()?;
            metadata = cursor.restore_metadata(metadata)?;
            let state = Arc::make_mut(&mut self.state);
            state.retention.invalidate();
            state
                .documents
                .get_mut(id)
                .expect("pinned document")
                .metadata = metadata;
            state.order.observe(id, metadata);
        }
        Ok(Some(metadata.into()))
    }

    fn get_metadata(&self, doc_id: DocId) -> StorageBackendResult<Option<DocumentMetadata>> {
        self.check_retained_read()?;
        Ok(self
            .state
            .documents
            .get(doc_id)
            .map(|stored| stored.metadata))
    }

    fn contains_doc_id(&self, doc_id: DocId) -> StorageBackendResult<bool> {
        self.check_retained_read()?;
        Ok(self.state.documents.contains_key(doc_id))
    }

    fn get_field(&self, doc_id: DocId, field: &str) -> StorageBackendResult<Option<Value>> {
        self.check_retained_read()?;
        Ok(self
            .state
            .documents
            .get(doc_id)
            .and_then(|stored| self.field(stored, field).cloned()))
    }

    fn get_fields_multi(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
    ) -> StorageBackendResult<BTreeMap<DocId, Vec<Value>>> {
        self.check_retained_read()?;
        Ok(doc_ids
            .iter()
            .filter_map(|doc_id| {
                let stored = self.state.documents.get(*doc_id)?;
                let values = fields
                    .iter()
                    .map(|field| self.field(stored, field).cloned().unwrap_or(Value::Null))
                    .collect();
                Some((*doc_id, values))
            })
            .collect())
    }

    fn for_each_fields_multi(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, Vec<Value>) -> bool,
    ) -> StorageBackendResult<()> {
        self.check_retained_read()?;
        for doc_id in doc_ids {
            self.check_retained_read()?;
            let values = self.state.documents.get(*doc_id).map_or_else(
                || vec![Value::Null; fields.len()],
                |stored| {
                    fields
                        .iter()
                        .map(|field| self.field(stored, field).cloned().unwrap_or(Value::Null))
                        .collect()
                },
            );
            if !visitor(*doc_id, values) {
                break;
            }
        }
        self.check_retained_read()
    }

    fn for_each_fields_multi_ref(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> StorageBackendResult<()> {
        self.check_retained_read()?;
        self.visit_fields_multi_ref_with_presence(doc_ids, fields, &mut |doc_id, _, values| {
            self.check_retained_read().is_ok() && visitor(doc_id, values)
        });
        self.check_retained_read()
    }

    fn for_each_fields_multi_ref_with_presence(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) -> StorageBackendResult<()> {
        self.check_retained_read()?;
        self.visit_fields_multi_ref_with_presence(doc_ids, fields, &mut |id, present, row| {
            self.check_retained_read().is_ok() && visitor(id, present, row)
        });
        self.check_retained_read()
    }

    fn for_each_fields_multi_borrowed(
        &self,
        ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        self.check_retained_read()?;
        let mut visited = 0;
        self.visit_fields_multi_ref_with_presence(ids, fields, &mut |id, present, values| {
            if self.check_retained_read().is_err() {
                return false;
            }
            visited += 1;
            visitor(id, present, values)
        });
        self.check_retained_read()?;
        Ok(Some(visited))
    }

    fn with_field_ref_controlled(
        &self,
        id: DocId,
        field: &str,
        control: &StorageReadControl,
        visitor: &mut dyn FnMut(Option<&Value>) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        self.check_retained_read()?;
        control.check()?;
        let value = self
            .state
            .documents
            .get(id)
            .and_then(|row| self.field(row, field));
        visitor(value)?;
        self.check_retained_read()?;
        control.check()
    }

    fn field_presence_controlled(
        &self,
        ids: &[DocId],
        fields: &[&str],
        control: &StorageReadControl,
    ) -> StorageBackendResult<BudgetedVec<bool>> {
        self.check_retained_read()?;
        control.check()?;
        let mut present = BudgetedVec::new(control.memory());
        for id in ids {
            self.check_retained_read()?;
            let row = self.state.documents.get(*id);
            for field in fields {
                control.check()?;
                present.push(row.is_some_and(|row| self.field(row, field).is_some()))?;
            }
        }
        control.check()?;
        self.check_retained_read()?;
        Ok(present)
    }

    fn get_shared_fields(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
    ) -> StorageBackendResult<Option<Vec<Option<SharedDocumentRow>>>> {
        self.check_retained_read()?;
        if self.retention.is_some() {
            return Ok(None);
        }
        Ok(Some(self.shared_fields(doc_ids, fields)))
    }

    fn find_doc_id_by_field(
        &self,
        field: &str,
        value: &Value,
    ) -> StorageBackendResult<Option<DocId>> {
        self.check_retained_read()?;
        Ok(self.state.documents.iter().find_map(|(doc_id, stored)| {
            (self.field(stored, field) == Some(value)).then_some(*doc_id)
        }))
    }

    fn find_doc_id_by_fields(
        &self,
        fields: &[String],
        values: &[Value],
    ) -> StorageBackendResult<Option<DocId>> {
        self.check_retained_read()?;
        if fields.is_empty() || fields.len() != values.len() {
            return Ok(None);
        }
        Ok(self.state.documents.iter().find_map(|(doc_id, stored)| {
            fields
                .iter()
                .zip(values.iter())
                .all(|(field, value)| self.field(stored, field).unwrap_or(&Value::Null) == value)
                .then_some(*doc_id)
        }))
    }

    fn patch_fields(
        &mut self,
        doc_id: DocId,
        updates: &BTreeMap<String, Value>,
    ) -> StorageBackendResult<bool> {
        self.admit_write()?;
        let Some(mut document) = self
            .state
            .documents
            .get(doc_id)
            .map(|stored| self.materialize_stored_document(stored))
        else {
            return Ok(false);
        };
        for (field, value) in updates {
            if matches!(value, Value::Null) {
                document.fields_mut().remove(field);
            } else {
                document.fields_mut().insert(field.clone(), value.clone());
            }
        }
        self.put_stored(doc_id, document)?;
        Ok(true)
    }

    fn delete(&mut self, doc_id: DocId) -> StorageBackendResult<()> {
        self.admit_write()?;
        if self.state.documents.contains_key(doc_id) {
            let state = Arc::make_mut(&mut self.state);
            state.retention.invalidate();
            let previous = state.documents.remove(doc_id).expect("selected document");
            state.row_payload_bytes -= previous.payload_bytes;
        }
        Ok(())
    }

    fn clear(&mut self) -> StorageBackendResult<()> {
        self.admit_write()?;
        self.projections = ProjectionCache::default();
        if let Some(state) = Arc::get_mut(&mut self.state) {
            *state = MemoryDocumentState::default();
        } else {
            self.state = Arc::default();
        }
        Ok(())
    }

    fn doc_ids(&self) -> StorageBackendResult<Vec<DocId>> {
        self.check_retained_read()?;
        Ok(self.state.documents.keys().copied().collect())
    }

    fn next_doc_id(&self, after: Option<DocId>) -> StorageBackendResult<Option<DocId>> {
        self.check_retained_read()?;
        Ok(match after {
            Some(after) => self
                .state
                .documents
                .range_from(Excluded(&after))
                .next()
                .map(|(doc_id, _)| *doc_id),
            None => self.state.documents.keys().next().copied(),
        })
    }

    fn next_doc_ids(&self, after: Option<DocId>, limit: usize) -> StorageBackendResult<Vec<DocId>> {
        self.check_retained_read()?;
        if limit == 0 {
            return Ok(Vec::new());
        }
        Ok(match after {
            Some(after) => self
                .state
                .documents
                .range_from(Excluded(&after))
                .take(limit)
                .map(|(doc_id, _)| *doc_id)
                .collect(),
            None => self.state.documents.keys().take(limit).copied().collect(),
        })
    }

    fn next_doc_ids_controlled(
        &self,
        after: Option<DocId>,
        limit: usize,
        control: &StorageReadControl,
    ) -> StorageBackendResult<BudgetedVec<DocId>> {
        self.check_retained_read()?;
        control.check()?;
        let mut ids = BudgetedVec::new(control.memory());
        let after = after.as_ref().map_or(Unbounded, Excluded);
        for (&id, _) in self.state.documents.range_from(after).take(limit) {
            self.check_retained_read()?;
            control.check()?;
            ids.push(id)?;
        }
        control.check()?;
        self.check_retained_read()?;
        Ok(ids)
    }

    fn next_shared_fields(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
    ) -> StorageBackendResult<Option<Vec<(DocId, SharedDocumentRow)>>> {
        let mut rows = Vec::new();
        let visited =
            self.visit_next_shared_rows(after, limit, limit, fields, &mut |id, input| {
                rows.push((id, input.into_owned()));
                true
            })?;
        Ok(visited.map(|_| rows))
    }

    fn visit_next_shared_rows(
        &self,
        after: Option<DocId>,
        limit: usize,
        _prefetch: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, super::SharedRowInput<'_>) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        self.check_retained_read()?;
        if self.retention.is_some() {
            return Ok(None);
        }
        Ok(Some(self.visit_shared_rows(after, limit, fields, visitor)))
    }

    fn for_each_next_shared_fields_borrowed(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> Option<usize> {
        if self.retention.is_some() {
            return None;
        }
        Some(self.visit_next_rows(after, limit, fields, visitor))
    }

    fn for_each_next_fields(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        if self.retention.is_none() {
            return Ok(Some(self.visit_next_rows(after, limit, fields, visitor)));
        }
        self.check_retained_read()?;
        let visited = self.visit_next_rows(after, limit, fields, &mut |id, row| {
            self.check_retained_read().is_ok() && visitor(id, row)
        });
        self.check_retained_read()?;
        Ok(Some(visited))
    }

    fn len(&self) -> StorageBackendResult<usize> {
        self.check_retained_read()?;
        Ok(self.state.documents.len())
    }

    fn snapshot(&self) -> StorageBackendResult<Arc<dyn DocumentStore>> {
        if let Some(retention) = &self.retention {
            return self.controlled_snapshot(&retention.control);
        }
        Ok(Arc::new(self.shared_snapshot()))
    }

    fn snapshot_with_control(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Arc<dyn DocumentStore>> {
        self.controlled_snapshot(control)
    }

    fn retained_snapshot(&self) -> StorageBackendResult<Option<Arc<dyn DocumentStore>>> {
        if self.retention.is_some() {
            return self.snapshot().map(Some);
        }
        Ok(None)
    }

    fn writable_snapshot(&self) -> StorageBackendResult<Box<dyn DocumentStore>> {
        self.admit_write()?;
        Ok(Box::new(self.shared_snapshot()))
    }
}

#[cfg(test)]
mod tests;
