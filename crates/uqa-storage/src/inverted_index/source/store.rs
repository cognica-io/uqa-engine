//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The text of a document store's indexed fields, read as a source a page of documents at a time.

use std::collections::{BTreeMap, VecDeque};
use std::sync::Arc;

use uqa_core::{CancellationToken, DocId, FieldName, Value};

use super::TextIndexSource;
use crate::backend::StorageBackendResult;
use crate::document_store::Document;
use crate::DocumentStore;

type ProjectText = dyn Fn(&Document, &[FieldName]) -> StorageBackendResult<BTreeMap<FieldName, String>>
    + Send
    + Sync;

/// The documents a page holds at most.
const PAGE_DOCUMENTS: usize = 1024;
/// The text a page holds, after which it ends at the next document.
const PAGE_TEXT_BYTES: usize = 4 << 20;

/// The text of the indexed fields of a document store's documents, read a page at a time in identity order. A document holding no text in those fields is not read.
pub struct DocumentTextSource {
    store: Arc<dyn DocumentStore>,
    fields: Vec<FieldName>,
    projection: Option<Arc<ProjectText>>,
    /// The last document a page read.
    after: Option<DocId>,
    page: VecDeque<(DocId, BTreeMap<FieldName, String>)>,
    done: bool,
    cancellation: Option<CancellationToken>,
}

impl DocumentTextSource {
    /// The text of `fields` in the documents of `store`, which should be an immutable view of them, as a snapshot is.
    pub fn new(
        store: Arc<dyn DocumentStore>,
        fields: Vec<FieldName>,
        cancellation: Option<CancellationToken>,
    ) -> Self {
        Self {
            store,
            fields,
            projection: None,
            after: None,
            page: VecDeque::new(),
            done: false,
            cancellation,
        }
    }

    /// A field computed from the row needs more than the stored field slices. Evaluate one document at a time inside the same page and cancellation limits.
    #[must_use]
    pub fn with_projection(
        mut self,
        project: impl Fn(&Document, &[FieldName]) -> StorageBackendResult<BTreeMap<FieldName, String>>
            + Send
            + Sync
            + 'static,
    ) -> Self {
        self.projection = Some(Arc::new(project));
        self
    }

    fn check(&self) -> StorageBackendResult<()> {
        if let Some(cancellation) = &self.cancellation {
            cancellation.check()?;
        }
        Ok(())
    }

    fn read_page(
        &mut self,
        visited: &mut impl FnMut(&[DocId]) -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        self.check()?;
        let ids = self.store.next_doc_ids(self.after, PAGE_DOCUMENTS)?;
        let Some(&last) = ids.last() else {
            self.done = true;
            return Ok(());
        };
        let mut page = std::mem::take(&mut self.page);
        let mut bytes = 0_usize;
        let mut ended = None;
        let mut append = |doc_id, text: BTreeMap<FieldName, String>| {
            if !text.is_empty() {
                for value in text.values() {
                    bytes = bytes.saturating_add(value.len());
                }
                page.push_back((doc_id, text));
            }
            if bytes >= PAGE_TEXT_BYTES
                || self
                    .cancellation
                    .as_ref()
                    .is_some_and(CancellationToken::is_cancelled)
            {
                ended = Some(doc_id);
                return false;
            }
            true
        };
        if let Some(project) = &self.projection {
            for &id in &ids {
                self.check()?;
                if let Some(row) = self.store.get(id)? {
                    if !append(id, project(&row, &self.fields)?) {
                        break;
                    }
                }
            }
        } else {
            let names = self.fields.iter().map(String::as_str).collect::<Vec<_>>();
            self.store
                .for_each_fields_multi_ref(&ids, &names, &mut |doc_id, values| {
                    let mut text = BTreeMap::new();
                    for (field, value) in self.fields.iter().zip(values) {
                        if let Value::Str(value) = value {
                            text.insert(field.clone(), value.clone());
                        }
                    }
                    append(doc_id, text)
                })?;
        }
        self.check()?;
        let count = ended.map_or(ids.len(), |last| ids.partition_point(|id| *id <= last));
        visited(&ids[..count])?;
        self.page = page;
        self.after = Some(ended.unwrap_or(last));
        Ok(())
    }

    /// Observe the identities actually scanned in each page, including rows with no indexed text.
    pub fn observing_pages<'a, F>(&'a mut self, visited: F) -> impl TextIndexSource + 'a
    where
        F: FnMut(&[DocId]) -> StorageBackendResult<()> + 'a,
    {
        ObservedPages {
            source: self,
            visited,
        }
    }
}

struct ObservedPages<'a, F> {
    source: &'a mut DocumentTextSource,
    visited: F,
}

impl<F: FnMut(&[DocId]) -> StorageBackendResult<()>> TextIndexSource for ObservedPages<'_, F> {
    fn next_document(
        &mut self,
    ) -> StorageBackendResult<Option<(DocId, BTreeMap<FieldName, String>)>> {
        while self.source.page.is_empty() && !self.source.done {
            self.source.read_page(&mut self.visited)?;
        }
        Ok(self.source.page.pop_front())
    }
}

impl TextIndexSource for DocumentTextSource {
    fn next_document(
        &mut self,
    ) -> StorageBackendResult<Option<(DocId, BTreeMap<FieldName, String>)>> {
        self.observing_pages(|_| Ok(())).next_document()
    }
}
