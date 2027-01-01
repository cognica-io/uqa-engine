//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Document storage abstraction.
//!
//! A `DocumentStore` maps [`DocId`] keys to field maps and supports
//! field-level access. Implementations include in-memory, provider-owned `SQLite`,
//! and Key/Value-backed implementations behind the same trait.

use std::collections::BTreeMap;
use std::sync::Arc;

use uqa_core::{memory::BudgetedVec, DocId, FieldName, PathSegment, Value};

use crate::backend::{StorageBackendError, StorageBackendResult};
use crate::read_control::StorageReadControl;

mod controlled_ids;
pub use controlled_ids::read_document_ids;
mod controlled_field;
pub use controlled_field::read_selected_field;
mod controlled_rows;
pub use controlled_rows::{read_stored_documents, RetainedDocumentPage};
mod controlled_presence;
pub use controlled_presence::read_field_presence;
mod shared_values;
pub use shared_values::{SharedDocumentProjection, SharedDocumentValues};
pub mod decoding;
pub mod identifiers;
pub mod image;
pub mod maximum;
mod tuple_location;
pub use tuple_location::TupleLocationCursor;
pub use uqa_core::TupleLocation;
mod tuple_migration;
pub use tuple_migration::{TupleLocationMigration, TupleMigrationRead, TupleMigrationRow};
mod retained;
pub use retained::{RetainedDocumentFields, RetainedStoredDocument};
mod retained_store;
pub use retained_store::{RetainedDocumentStore, RetainedDocumentStoreBuilder};

/// Document field map. Keys are field names; values are dynamic.
pub type Document = BTreeMap<FieldName, Value>;

/// A sequential scan visits the current version. A bitmap produced by
/// an index visits the root of a heap-only update chain on the same page.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum TupleScan {
    Heap,
    Index,
}

/// A monotone append certifies that scanning the identity map already visits
/// heap positions in order. Deleting any subset preserves that implication.
/// An out-of-order write invalidates the proof for this generation only.
#[derive(Debug, Clone, Copy, Default)]
pub struct TupleOrder(TupleSequence);

#[derive(Debug, Clone, Copy, Default)]
enum TupleSequence {
    #[default]
    Empty,
    Last(DocId, Option<uqa_core::TupleLocation>),
    Unknown,
}

impl TupleOrder {
    #[must_use]
    pub fn is_ordered(&self) -> bool {
        !matches!(self.0, TupleSequence::Unknown)
    }

    /// Extend the proof with one document and its visible version header.
    pub fn observe(&mut self, id: DocId, metadata: DocumentMetadata) {
        use TupleSequence::{Empty, Last, Unknown};
        if metadata.index_root_offset().is_some() {
            self.0 = Unknown;
            return;
        }
        let location = metadata.tuple_location();
        self.0 = match self.0 {
            Empty => Last(id, location),
            Last(last, prior) if last < id && prior <= location => Last(id, location),
            _ => Unknown,
        };
    }
}

/// Storage-owned tuple metadata that must never share the user field namespace.
#[derive(Debug, Clone, Copy, Default, PartialEq, Eq)]
pub struct DocumentMetadata {
    xmin: Option<u32>,
    location: Option<TupleLocation>,
    index_root: Option<std::num::NonZeroU16>,
    command_id: Option<u32>,
    xmax: Option<crate::mvcc::TupleXmax>,
}

impl DocumentMetadata {
    #[must_use]
    pub const fn with_tuple_xmin(xmin: u32) -> Self {
        Self {
            xmin: Some(xmin),
            location: None,
            index_root: None,
            command_id: None,
            xmax: None,
        }
    }

    #[must_use]
    pub const fn tuple_xmin(self) -> Option<u32> {
        self.xmin
    }

    /// The locker, writer or `MultiXact` observed on this version.
    #[must_use]
    pub const fn tuple_xmax(self) -> Option<crate::mvcc::TupleXmax> {
        self.xmax
    }

    /// Observe the current physical mark on a copy of the row header. A lock preserves the command word. Retirement replaces it, including when the outgoing command is zero.
    #[must_use]
    pub fn with_tuple_mark(self, mark: crate::mvcc::TupleVersionMark) -> Self {
        Self {
            xmax: Some(mark.xmax),
            command_id: mark.retiring_command.or(self.command_id),
            ..self
        }
    }

    #[must_use]
    pub const fn with_tuple_location(self, location: TupleLocation) -> Self {
        Self {
            location: Some(location),
            index_root: None,
            ..self
        }
    }

    #[must_use]
    pub const fn tuple_location(self) -> Option<TupleLocation> {
        self.location
    }

    pub(crate) fn with_position_from(self, position: Self) -> Self {
        Self {
            location: position.location,
            index_root: position.index_root,
            ..self
        }
    }

    /// Only a heap-only successor needs an explicit offset. All other
    /// versions are themselves the target of any newly written index entry.
    #[must_use]
    pub fn index_root_offset(self) -> Option<u16> {
        self.index_root.map(std::num::NonZeroU16::get)
    }

    pub fn with_index_root_offset(self, offset: u16) -> StorageBackendResult<Self> {
        let index_root = std::num::NonZeroU16::new(offset)
            .filter(|root| {
                self.location
                    .is_some_and(|current| root.get() < current.offset())
            })
            .ok_or_else(|| StorageBackendError::Other("invalid tuple index root offset".into()))?;
        Ok(Self {
            index_root: Some(index_root),
            ..self
        })
    }

    #[must_use]
    pub fn scan_location(self, scan: TupleScan) -> Option<TupleLocation> {
        match (scan, self.index_root) {
            (TupleScan::Index, Some(root)) => {
                TupleLocation::new(self.location?.block(), root.get())
            }
            _ => self.location,
        }
    }

    /// The raw command word of this physical row version.
    #[must_use]
    pub const fn tuple_command_id(self) -> Option<u32> {
        self.command_id
    }

    #[must_use]
    pub const fn with_tuple_command_id(self, command_id: u32) -> Self {
        Self {
            command_id: Some(command_id),
            ..self
        }
    }
}

/// One persisted tuple, split into its public fields and storage-owned metadata.
#[derive(Debug, Clone, Default, PartialEq)]
pub struct StoredDocument {
    fields: Document,
    metadata: DocumentMetadata,
}

impl StoredDocument {
    #[must_use]
    pub fn new(fields: Document) -> Self {
        Self {
            fields,
            metadata: DocumentMetadata::default(),
        }
    }

    #[must_use]
    pub fn with_metadata(fields: Document, metadata: DocumentMetadata) -> Self {
        Self { fields, metadata }
    }

    #[must_use]
    pub fn fields(&self) -> &Document {
        &self.fields
    }

    #[must_use]
    pub fn fields_mut(&mut self) -> &mut Document {
        &mut self.fields
    }

    #[must_use]
    pub fn metadata(&self) -> DocumentMetadata {
        self.metadata
    }

    #[must_use]
    pub fn into_fields(self) -> Document {
        self.fields
    }

    #[must_use]
    pub fn into_parts(self) -> (Document, DocumentMetadata) {
        (self.fields, self.metadata)
    }
}

const MISSING_SHARED_SLOT: usize = usize::MAX;
static SHARED_NULL_VALUE: Value = Value::Null;

/// A positional projection that shares an in-memory document's stored values.
///
/// Persistent backends still decode owned rows through the ordinary bulk
/// methods. The memory backend exposes this optional representation so a
/// physical scan can carry storage-owned values through joins without
/// cloning them.
#[derive(Debug, Clone, PartialEq)]
pub struct SharedDocumentRow {
    values: SharedDocumentValues,
    projection: SharedDocumentProjection,
}

/// A page visitor may inspect indexed fields before retaining their original owners.
/// A provider with a prevalidated page transfers its existing row on selection.
pub struct SharedRowInput<'a>(SharedRowSource<'a>);

enum SharedRowSource<'a> {
    Borrowed(&'a SharedDocumentValues, &'a SharedDocumentProjection),
    Buffered(SharedDocumentRow, usize),
}

impl SharedRowInput<'_> {
    /// Remaining inputs including this one when the provider validated a
    /// complete buffer. A direct scan can continue across input pages without
    /// opening another fallible buffer before publishing selected rows.
    #[inline]
    pub fn buffered_rows_remaining(&self) -> Option<usize> {
        match &self.0 {
            SharedRowSource::Borrowed(..) => None,
            SharedRowSource::Buffered(_, remaining) => Some(*remaining),
        }
    }

    #[inline]
    pub fn indexed_values(&self) -> (&[Value], &[usize]) {
        match &self.0 {
            SharedRowSource::Borrowed(values, projection) => (values, projection),
            SharedRowSource::Buffered(row, _) => row.indexed_values(),
        }
    }

    #[inline]
    pub fn into_owned(self) -> SharedDocumentRow {
        match self.0 {
            SharedRowSource::Borrowed(values, projection) => {
                SharedDocumentRow::new(values.clone(), projection.clone())
            }
            SharedRowSource::Buffered(row, _) => row,
        }
    }
}

impl SharedDocumentRow {
    pub(crate) fn new(values: SharedDocumentValues, projection: SharedDocumentProjection) -> Self {
        debug_assert!(projection
            .iter()
            .all(|slot| *slot == MISSING_SHARED_SLOT || *slot < values.len()));
        Self { values, projection }
    }

    /// Populate a reusable borrowed projection for predicate evaluation.
    pub fn project<'a>(&'a self, output: &mut Vec<&'a Value>) {
        output.clear();
        output.extend(self.projection.iter().map(|slot| {
            if *slot == MISSING_SHARED_SLOT {
                &SHARED_NULL_VALUE
            } else {
                &self.values[*slot]
            }
        }));
    }

    /// Borrow the projection through an inline reference array. Relational
    /// tables normally have far fewer than 32 requested fields, so predicate
    /// evaluation needs no scratch allocation.
    pub fn with_projected<R>(&self, visitor: impl FnOnce(&[&Value]) -> R) -> R {
        const INLINE_FIELDS: usize = 32;
        if self.projection.len() <= INLINE_FIELDS {
            let mut projected = [&SHARED_NULL_VALUE; INLINE_FIELDS];
            for (output, slot) in projected.iter_mut().zip(self.projection.iter()) {
                if *slot != MISSING_SHARED_SLOT {
                    *output = &self.values[*slot];
                }
            }
            visitor(&projected[..self.projection.len()])
        } else {
            let projected = self
                .projection
                .iter()
                .map(|slot| {
                    if *slot == MISSING_SHARED_SLOT {
                        &SHARED_NULL_VALUE
                    } else {
                        &self.values[*slot]
                    }
                })
                .collect::<Vec<_>>();
            visitor(&projected)
        }
    }

    /// Borrow the storage-owned values and the projection from requested field positions to value slots. A `usize::MAX` projection slot represents a missing field and therefore SQL NULL.
    pub fn indexed_values(&self) -> (&[Value], &[usize]) {
        (&self.values, &self.projection)
    }

    /// Export an ordinary shared vector through the legacy unbudgeted result boundary. Ordinary rows preserve their original value allocation and every row preserves its original projection; retained image rows copy their values while the source lease is live. Internal physical scans use `into_shared_parts` to preserve the original owner without copying.
    pub fn into_parts(self) -> (Arc<Vec<Value>>, Arc<[usize]>) {
        let values = match self.values {
            SharedDocumentValues::Ordinary(values) => values,
            SharedDocumentValues::Retained(values) => Arc::new((**values).clone()),
        };
        (values, self.projection.shared_slots())
    }

    /// Transfer the exact native value owner, including its original admission, and the fragment-local projection without copying either allocation.
    pub fn into_shared_parts(self) -> (SharedDocumentValues, SharedDocumentProjection) {
        (self.values, self.projection)
    }
}

/// Mutating methods are fallible: persistent backends surface their write failures so callers (engine DML, upserts, referential rewrites) can abort the enclosing transaction instead of silently committing a partially-applied statement. A rewrite that deletes a row and then fails to re-insert it must never look like success.
pub trait DocumentStore: Send + Sync {
    /// Keep decrypted private record blocks available for a series of point reads. The scope owns only bounded read workspace and does not change the visibility of subsequent reads.
    fn retain_point_reads(
        &self,
        _scope: &mut crate::mvcc::PrivateRecordReadScope,
        control: &StorageReadControl,
    ) -> StorageBackendResult<()> {
        control.check()
    }

    /// Immutable native owner of the complete row image, including fields and tuple metadata. Unknown owners use the captured generation and bounded image codec.
    fn image_document_owner(
        &self,
        _doc_id: DocId,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<crate::memory_capture::MemoryImageOwner>> {
        control.check()?;
        Ok(None)
    }

    /// Borrow a resumable evaluated document image from this exact read view. The cursor header is admitted before allocation, payloads remain owned by the source, and reads retain both source and invoking cancellation. Unsupported owners do not materialize a document or execute SQL as a fallback.
    fn image_document_reader<'a>(
        &'a self,
        _doc_id: DocId,
        _control: &'a StorageReadControl,
    ) -> StorageBackendResult<Option<crate::image_io::ImageReader<'a>>> {
        Err(StorageBackendError::Other(
            "document image reader is unsupported by this owner".into(),
        ))
    }

    /// Stream an evaluated document image from this exact read view, returning `None` for an absent document. Only owners with a lossless image codec implement this method; the default does not collect or re-evaluate fields. This primitive does not capture a committed Engine backup cut.
    fn write_image_document(
        &self,
        _doc_id: DocId,
        _output: &mut dyn std::io::Write,
        _control: &StorageReadControl,
    ) -> StorageBackendResult<Option<u64>> {
        Err(StorageBackendError::Other(
            "document image export is unsupported by this owner".into(),
        ))
    }

    /// Persist one typed storage record. Every backend owns the physical representation of tuple metadata and must keep it outside the public field map.
    fn put_stored(&mut self, doc_id: DocId, document: StoredDocument) -> StorageBackendResult<()>;

    /// Persist a document whose identity no document of the table ever had, as the caller has established from the identity watermark of `namespace`. A provider that keys its records by that namespace may write them without reading what they would replace, and only while it stores the table under that namespace; a record that exists after all fails the commit. The default replaces as `put_stored` does.
    fn put_stored_unused(
        &mut self,
        doc_id: DocId,
        document: StoredDocument,
        namespace: identifiers::DocumentIdNamespace,
    ) -> StorageBackendResult<()> {
        let _ = namespace;
        self.put_stored(doc_id, document)
    }

    /// Read one typed storage record without projecting metadata into user fields.
    fn get_stored(&self, doc_id: DocId) -> StorageBackendResult<Option<StoredDocument>>;

    /// Read one fixed view into a charged page in exactly the requested order, preserving duplicates and missing rows. The page and every decoded field payload retain the invoking allowance. Unsupported providers must not fall back to unbounded owned materialization.
    fn get_stored_many_controlled(
        &self,
        doc_ids: &[DocId],
        control: &StorageReadControl,
    ) -> StorageBackendResult<RetainedDocumentPage> {
        control.check()?;
        if doc_ids.is_empty() {
            return Ok(BudgetedVec::new(control.memory()));
        }
        Err(StorageBackendError::Other(
            "controlled whole-document reads are not supported by this store".into(),
        ))
    }

    /// Read field existence on one selected view, in document-major and then field order. A stored NULL is present; an absent field or document is not. The returned boolean buffer retains the invoking allowance. The default uses controlled rows without invoking legacy owned materializers; stores can inspect their existing field layout without copying values.
    fn field_presence_controlled(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
        control: &StorageReadControl,
    ) -> StorageBackendResult<BudgetedVec<bool>> {
        controlled_presence::from_controlled_rows(self, doc_ids, fields, control)
    }

    /// Borrow one selected field, preserving absence versus stored NULL. The visitor runs exactly once while the provider keeps the value and its decoding allowance alive. Immutable stores can lend an existing scalar without allocating a projection or presence page.
    fn with_field_ref_controlled(
        &self,
        doc_id: DocId,
        field: &str,
        control: &StorageReadControl,
        visitor: &mut dyn FnMut(Option<&Value>) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        controlled_field::visit_selected_field(self, doc_id, field, control, visitor)
    }

    /// Replace public fields while preserving metadata already owned by the stored tuple. Engine code that creates a new tuple version must call [`DocumentStore::put_stored`] with the new metadata explicitly.
    fn put(&mut self, doc_id: DocId, document: Document) -> StorageBackendResult<()> {
        let metadata = self.get_metadata(doc_id)?.unwrap_or_default();
        self.put_stored(doc_id, StoredDocument::with_metadata(document, metadata))
    }

    fn get(&self, doc_id: DocId) -> StorageBackendResult<Option<Document>> {
        self.get_stored(doc_id)
            .map(|document| document.map(StoredDocument::into_fields))
    }

    /// Bulk variant of [`DocumentStore::get_stored`].
    fn get_stored_many(
        &self,
        doc_ids: &[DocId],
    ) -> StorageBackendResult<BTreeMap<DocId, StoredDocument>> {
        let mut out = BTreeMap::new();
        for doc_id in doc_ids {
            if let Some(document) = self.get_stored(*doc_id)? {
                out.insert(*doc_id, document);
            }
        }
        Ok(out)
    }

    /// Whether ascending document identities are known to visit this snapshot in
    /// ascending physical tuple order. Unknown order requires inspecting headers.
    fn ids_follow_tuple_order(&self) -> bool {
        false
    }

    /// Determine whether a full heap scan can stream in ID order. Unlike
    /// the constant-time hint, this may inspect the snapshot's headers.
    /// Point and range lookups must only inspect their own candidates.
    fn scan_ids_follow_tuple_order(
        &self,
        control: &StorageReadControl,
    ) -> StorageBackendResult<bool> {
        control.check()?;
        Ok(self.ids_follow_tuple_order())
    }

    /// Read an address in this snapshot. Unlocated documents and absent
    /// candidate keys have no address. Consumers still check visibility.
    fn visible_tuple_location(
        &self,
        id: DocId,
        scan: TupleScan,
    ) -> StorageBackendResult<Option<TupleLocation>> {
        Ok(self
            .get_metadata(id)?
            .and_then(|header| header.scan_location(scan)))
    }

    /// Read one tuple's storage metadata without exposing it as a field.
    fn get_metadata(&self, doc_id: DocId) -> StorageBackendResult<Option<DocumentMetadata>> {
        self.get_stored(doc_id)
            .map(|document| document.map(|document| document.metadata()))
    }

    /// Read one version's header from the selected storage view. Encoded
    /// stores can skip user fields when reconstructing transaction IDs.
    fn read_tuple_metadata(
        &self,
        id: DocId,
        _read: TupleMigrationRead,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<DocumentMetadata>> {
        control.check()?;
        self.get_metadata(id)
    }

    /// Inspect one predecessor header or assign its missing address from the supplied cursor.
    /// The caller pins the table for both passes. Return None only for a missing row.
    /// Stores with separate payloads can preserve those records without materializing them.
    fn migrate_tuple_location(
        &mut self,
        id: DocId,
        read: TupleMigrationRead,
        cursor: Option<&mut TupleLocationCursor>,
        control: &StorageReadControl,
    ) -> StorageBackendResult<Option<TupleMigrationRow>> {
        read.migrate_owned(self, id, cursor, control)
    }

    fn contains_doc_id(&self, doc_id: DocId) -> StorageBackendResult<bool> {
        Ok(self.get(doc_id)?.is_some())
    }
    fn delete(&mut self, doc_id: DocId) -> StorageBackendResult<()>;
    fn clear(&mut self) -> StorageBackendResult<()>;

    /// Read a single field. Returns an owned [`Value`] so persistent
    /// backends (`SQLite`, ...) can decode on demand without reaching
    /// for a reference into a transient row.
    fn get_field(&self, doc_id: DocId, field: &str) -> StorageBackendResult<Option<Value>> {
        Ok(self
            .get(doc_id)?
            .and_then(|document| document.get(field).cloned()))
    }

    /// Find the first document whose top-level field equals `value`.
    /// Persistent stores can override this with an indexed or JSON-path
    /// lookup so point updates do not have to materialise every row.
    fn find_doc_id_by_field(
        &self,
        field: &str,
        value: &Value,
    ) -> StorageBackendResult<Option<DocId>> {
        for doc_id in self.doc_ids()? {
            if self.get_field(doc_id, field)?.as_ref() == Some(value) {
                return Ok(Some(doc_id));
            }
        }
        Ok(None)
    }

    /// Apply top-level field updates without requiring callers to
    /// materialise the whole document. `Value::Null` matches `put` by
    /// removing the stored field. `Ok(false)` means the document does
    /// not exist; write failures surface as `Err`.
    fn patch_fields(
        &mut self,
        doc_id: DocId,
        updates: &BTreeMap<String, Value>,
    ) -> StorageBackendResult<bool> {
        let Some(mut document) = self.get_stored(doc_id)? else {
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

    /// Bulk variant of [`DocumentStore::get`]. Ids without a stored
    /// document are absent from the result. The default implementation
    /// walks each id one at a time; persistent backends should
    /// override to batch the reads into few queries.
    fn get_many(&self, doc_ids: &[DocId]) -> StorageBackendResult<BTreeMap<DocId, Document>> {
        let mut out = BTreeMap::new();
        for doc_id in doc_ids {
            if let Some(document) = self.get(*doc_id)? {
                out.insert(*doc_id, document);
            }
        }
        Ok(out)
    }

    /// Fetch several top-level fields for many documents. The result
    /// vector is aligned with `fields`; missing fields come back as
    /// [`Value::Null`], ids without a document are absent. Persistent
    /// backends override this to extract all fields in one scan
    /// instead of materialising whole documents.
    fn get_fields_multi(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
    ) -> StorageBackendResult<BTreeMap<DocId, Vec<Value>>> {
        let mut out = BTreeMap::new();
        for doc_id in doc_ids {
            let Some(document) = self.get(*doc_id)? else {
                continue;
            };
            let values = fields
                .iter()
                .map(|field| document.get(*field).cloned().unwrap_or(Value::Null))
                .collect();
            out.insert(*doc_id, values);
        }
        Ok(out)
    }

    /// Visit a column projection in the caller's document-id order.
    /// The callback receives one owned row at a time, allowing scan and
    /// aggregate pipelines to avoid materialising a second doc-id map.
    /// Returning `false` stops the visit early. Missing documents yield
    /// a row of NULLs, matching row-evaluator semantics.
    fn for_each_fields_multi(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, Vec<Value>) -> bool,
    ) -> StorageBackendResult<()> {
        let mut projected = self.get_fields_multi(doc_ids, fields)?;
        for doc_id in doc_ids {
            let values = projected
                .remove(doc_id)
                .unwrap_or_else(|| vec![Value::Null; fields.len()]);
            if !visitor(*doc_id, values) {
                break;
            }
        }
        Ok(())
    }

    /// Visit a column projection by reference when the backend can keep
    /// decoded values alive for the duration of the callback. The default
    /// adapter preserves the backend's owned/batched projection path;
    /// in-memory stores override it to avoid cloning every projected value.
    fn for_each_fields_multi_ref(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> StorageBackendResult<()> {
        self.for_each_fields_multi(doc_ids, fields, &mut |doc_id, values| {
            let references: Vec<&Value> = values.iter().collect();
            visitor(doc_id, &references)
        })
    }

    /// Visit a projection together with whether each requested document
    /// actually exists. This avoids a separate `contains_doc_id` probe when a
    /// caller must distinguish a missing document from an existing document
    /// whose requested fields are all NULL.
    fn for_each_fields_multi_ref_with_presence(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) -> StorageBackendResult<()> {
        if fields.is_empty() {
            for doc_id in doc_ids {
                if !visitor(*doc_id, self.contains_doc_id(*doc_id)?, &[]) {
                    break;
                }
            }
            return Ok(());
        }

        let projected = self.get_fields_multi(doc_ids, fields)?;
        let null = Value::Null;
        let missing = vec![&null; fields.len()];
        for doc_id in doc_ids {
            let Some(values) = projected.get(doc_id) else {
                if !visitor(*doc_id, false, &missing) {
                    break;
                }
                continue;
            };
            let references = values.iter().collect::<Vec<_>>();
            if !visitor(*doc_id, true, &references) {
                break;
            }
        }
        Ok(())
    }

    /// Return rows aligned with `doc_ids` as shared positional projections
    /// when the backend owns stable decoded value vectors. `None` means the
    /// backend does not support zero-copy projection; entries inside the
    /// returned vector are `None` only for missing document ids.
    fn get_shared_fields(
        &self,
        _doc_ids: &[DocId],
        _fields: &[&str],
    ) -> StorageBackendResult<Option<Vec<Option<SharedDocumentRow>>>> {
        Ok(None)
    }

    /// Bulk variant of [`DocumentStore::get_field`]. The default
    /// implementation walks each id one at a time; persistent backends
    /// should override to run a single batched query.
    fn get_fields_bulk(
        &self,
        doc_ids: &[DocId],
        field: &str,
    ) -> StorageBackendResult<BTreeMap<DocId, Value>> {
        let mut out = BTreeMap::new();
        for doc_id in doc_ids {
            out.insert(
                *doc_id,
                self.get_field(*doc_id, field)?.unwrap_or(Value::Null),
            );
        }
        Ok(out)
    }

    /// Return `true` if any document has `field == value`.
    fn has_value(&self, field: &str, value: &Value) -> StorageBackendResult<bool> {
        for doc_id in self.doc_ids()? {
            if self.get_field(doc_id, field)?.as_ref() == Some(value) {
                return Ok(true);
            }
        }
        Ok(false)
    }

    /// Find the first document whose top-level fields match every
    /// requested value.
    fn find_doc_id_by_fields(
        &self,
        fields: &[String],
        values: &[Value],
    ) -> StorageBackendResult<Option<DocId>> {
        if fields.is_empty() || fields.len() != values.len() {
            return Ok(None);
        }
        for doc_id in self.doc_ids()? {
            let mut matches = true;
            for (field, value) in fields.iter().zip(values) {
                if self.get_field(doc_id, field)?.unwrap_or(Value::Null) != *value {
                    matches = false;
                    break;
                }
            }
            if matches {
                return Ok(Some(doc_id));
            }
        }
        Ok(None)
    }

    /// Evaluate a hierarchical path expression against a document.
    fn eval_path(
        &self,
        doc_id: DocId,
        path: &[PathSegment],
    ) -> StorageBackendResult<Option<Value>> {
        let Some(document) = self.get(doc_id)? else {
            return Ok(None);
        };
        Ok(eval_path_in_document(&document, path))
    }

    fn doc_ids(&self) -> StorageBackendResult<Vec<DocId>>;

    /// Return the first stored document id strictly greater than `after`, or
    /// the first id when `after` is `None`. Scan operators use this cursor API
    /// so a full table scan does not need a cardinality-sized id vector before
    /// it can yield its first row.
    fn next_doc_id(&self, after: Option<DocId>) -> StorageBackendResult<Option<DocId>> {
        Ok(self
            .doc_ids()?
            .into_iter()
            .filter(|doc_id| after.is_none_or(|after| *doc_id > after))
            .min())
    }

    /// Return up to `limit` document ids strictly greater than `after`, in
    /// ascending order. Scan operators use this bounded cursor instead of
    /// reacquiring their store lock and issuing one backend lookup per row.
    fn next_doc_ids(&self, after: Option<DocId>, limit: usize) -> StorageBackendResult<Vec<DocId>> {
        if limit == 0 {
            return Ok(Vec::new());
        }
        let mut doc_ids = self.doc_ids()?;
        doc_ids.sort_unstable();
        Ok(doc_ids
            .into_iter()
            .filter(|doc_id| after.is_none_or(|after| *doc_id > after))
            .take(limit)
            .collect())
    }

    /// Read at most `limit` identities in strictly ascending order after `after`, retaining the supplied allowance with the output. Implementations reserve producer scratch and output before allocation, preserve this store's selected view, and never read document payloads. The default rejects unsupported providers without calling an unbounded owned cursor; empty requests still honor cancellation. Controlled consumers use [`read_document_ids`] to validate the returned page and its allowance.
    fn next_doc_ids_controlled(
        &self,
        _after: Option<DocId>,
        limit: usize,
        control: &StorageReadControl,
    ) -> StorageBackendResult<BudgetedVec<DocId>> {
        control.check()?;
        if limit == 0 {
            return Ok(BudgetedVec::new(control.memory()));
        }
        Err(StorageBackendError::Other(
            "controlled document identity reads are not supported".into(),
        ))
    }

    /// Return the next bounded id range and its shared positional projections
    /// in one storage traversal when stable decoded rows are available.
    /// `None` lets persistent backends use the ordinary id + projection path.
    fn next_shared_fields(
        &self,
        _after: Option<DocId>,
        _limit: usize,
        _fields: &[&str],
    ) -> StorageBackendResult<Option<Vec<(DocId, SharedDocumentRow)>>> {
        Ok(None)
    }

    /// Visit stable rows in the same order as the shared page reader. The visitor
    /// only evaluates positional inputs and constructs physical rows. It must not
    /// reenter storage. A false return includes the current row in the visited
    /// count and stops before the next callback. Providers with fallible reads
    /// complete their page validation before exposing any row. The prefetch
    /// count limits how many rows a buffered provider can acquire ahead of
    /// the visitor. Direct visitors may consume up to the full request limit.
    fn visit_next_shared_rows(
        &self,
        after: Option<DocId>,
        limit: usize,
        prefetch: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, SharedRowInput<'_>) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        let Some(rows) = self.next_shared_fields(after, limit.min(prefetch.max(1)), fields)? else {
            return Ok(None);
        };
        let mut visited = 0;
        let total = rows.len();
        for (id, row) in rows {
            let input = SharedRowInput(SharedRowSource::Buffered(row, total - visited));
            visited += 1;
            if !visitor(id, input) {
                break;
            }
        }
        Ok(Some(visited))
    }

    /// Visit the same ordered fields as `next_shared_fields` directly from stable decoded memory, without acquiring ownership for each row. This opt-in path must have no fallible provider reads, decoding, or effects that ordinary shared-page construction would perform before the visitor. The visitor must not reenter storage or invoke host callbacks; `false` stops before the next row. Support is stable for this read owner: an eligible provider returns `Some(0)` for a zero limit; `None` always declines without calling the visitor.
    fn for_each_next_shared_fields_borrowed(
        &self,
        _after: Option<DocId>,
        _limit: usize,
        _fields: &[&str],
        _visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> Option<usize> {
        None
    }

    /// Visit the next bounded id range through a reusable borrowed projection of each backend-owned row. Missing fields are exposed as SQL NULL. `Some(count)` means the backend supports this borrowed cursor and reports how many rows it visited; `None` selects the ordinary cursor path without invoking `visitor`.
    fn for_each_next_fields(
        &self,
        _after: Option<DocId>,
        _limit: usize,
        _fields: &[&str],
        _visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        Ok(None)
    }

    /// Visit a bounded ascending projection while permitting the provider to retain a physical read borrow. The caller must not reenter storage, invoke host callbacks, or execute nested SQL from `visitor`. Missing fields are SQL NULL; stopping the visitor must not decode later rows. `None` must leave the visitor uncalled. Providers without a physical borrow reuse their ordinary projected cursor.
    fn for_each_next_fields_borrowed(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        self.for_each_next_fields(after, limit, fields, visitor)
    }

    /// Visit requested point projections, including missing rows and duplicate IDs, in caller order while allowing a physical read borrow. Neither the visitor nor its callees may reenter storage, invoke host callbacks, or execute nested SQL. A stopped visitor must not read later IDs. `Some(count)` counts callbacks; `None` must leave the visitor uncalled and selects the ordinary projection path.
    fn for_each_fields_multi_borrowed(
        &self,
        _ids: &[DocId],
        _fields: &[&str],
        _visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) -> StorageBackendResult<Option<usize>> {
        Ok(None)
    }

    fn max_doc_id(&self) -> StorageBackendResult<DocId> {
        Ok(self.doc_ids()?.into_iter().max().unwrap_or(0))
    }

    /// Retain the current committed/private view for a key-only maximum lookup. Each advance consumes at most one physical record slot, including a tombstone. Unsupported stores reject without collecting document identities.
    fn begin_max_doc_id_input(
        &self,
        maximum_key_bytes: usize,
        control: &StorageReadControl,
    ) -> StorageBackendResult<maximum::MaximumDocIdInput> {
        maximum::validate_limit(maximum_key_bytes, control)?;
        Err(StorageBackendError::Other(
            "retained document maximum input is not supported".into(),
        ))
    }

    fn len(&self) -> StorageBackendResult<usize>;

    fn is_empty(&self) -> StorageBackendResult<bool> {
        Ok(self.len()? == 0)
    }

    /// Iterate over `(doc_id, document)` pairs in id order. The default
    /// implementation fetches each document individually; SQLite-backed
    /// stores override with a single query.
    fn iter_all(&self) -> StorageBackendResult<Box<dyn Iterator<Item = (DocId, Document)> + '_>> {
        let mut ids = self.doc_ids()?;
        ids.sort_unstable();
        let snapshot = self.snapshot()?;
        let mut rows = Vec::with_capacity(ids.len());
        for doc_id in ids {
            if let Some(document) = snapshot.get(doc_id)? {
                rows.push((doc_id, document));
            }
        }
        Ok(Box::new(rows.into_iter()))
    }

    /// Read-only handle suitable for an `ExecutionContext`. Persistent backends may share a connection; memory stores share immutable generations isolated from later writes.
    fn snapshot(&self) -> StorageBackendResult<Arc<dyn DocumentStore>>;

    /// Capture an immutable generation under the supplied retention allowance and cancellation. Unsupported owners return an error without collecting or reopening their data. Repeated captures of an already controlled owner keep its original retention and cancellation scope.
    fn snapshot_with_control(
        &self,
        _control: &StorageReadControl,
    ) -> StorageBackendResult<Arc<dyn DocumentStore>> {
        Err(StorageBackendError::Other(
            "controlled document snapshots are not supported by this backend".into(),
        ))
    }

    /// Share an already immutable retained view, preserving its selected rows, allocation owners and cancellation boundary. This capability must not capture a new live view or copy row payloads. The default reports that controlled copying is required without invoking the legacy `snapshot` method, whose persistent implementations may share a mutable connection.
    fn retained_snapshot(&self) -> StorageBackendResult<Option<Arc<dyn DocumentStore>>> {
        Ok(None)
    }

    /// Independent writable copy used by the in-memory engine transaction
    /// rollback path. Persistent engines restore through their backend
    /// transaction and need not implement this operation.
    fn writable_snapshot(&self) -> StorageBackendResult<Box<dyn DocumentStore>> {
        Err(StorageBackendError::Other(
            "writable document-store snapshots are not supported by this backend".into(),
        ))
    }
}

/// Walk a document along a [`PathSegment`] sequence: strings descend into
/// maps, integers descend into lists, and the implicit array-wildcard rule
/// applies a string component over every map element of an array.
pub fn eval_path_in_document(doc: &Document, path: &[PathSegment]) -> Option<Value> {
    let (PathSegment::Key(root), mut rest) = path.split_first()? else {
        return None;
    };
    let mut value = doc.get(root)?;
    while let Some((segment, tail)) = rest.split_first() {
        value = match (value, segment) {
            (Value::Map(fields), PathSegment::Key(key)) => fields.get(key)?,
            (Value::List(items), PathSegment::Index(index)) => items.get(*index)?,
            (Value::List(items), PathSegment::Key(_)) => {
                // Consecutive keys project through maps in each element. An index
                // selects from the resulting sequence after missing keys are skipped.
                let key_count = rest
                    .iter()
                    .take_while(|part| matches!(part, PathSegment::Key(_)))
                    .count();
                let (keys, suffix) = rest.split_at(key_count);
                let mut projected = items.iter().filter_map(|item| {
                    keys.iter().try_fold(item, |item, key| match (item, key) {
                        (Value::Map(fields), PathSegment::Key(key)) => fields.get(key),
                        _ => None,
                    })
                });
                if let Some((PathSegment::Index(index), suffix)) = suffix.split_first() {
                    value = projected.nth(*index)?;
                    rest = suffix;
                    continue;
                }
                return Some(Value::List(projected.cloned().collect()));
            }
            _ => return None,
        };
        rest = tail;
    }
    Some(value.clone())
}

mod memory;

pub use memory::{MemoryDocumentStore, MemoryDocumentStoreBuilder};
