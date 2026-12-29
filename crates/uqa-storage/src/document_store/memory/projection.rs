//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Layout-compiled borrowed and shared field projection.

use crate::document_store::{
    SharedDocumentProjection, SharedRowInput, SharedRowSource, MISSING_SHARED_SLOT,
};

use super::{DocId, MemoryDocumentRow, MemoryDocumentStore, SharedDocumentRow, Value};

mod cache;
pub(super) use cache::ProjectionCache;
use cache::ProjectionPage;

impl MemoryDocumentStore {
    pub(super) fn visit_next_rows(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, &[&Value]) -> bool,
    ) -> usize {
        use std::ops::Bound::{Excluded, Unbounded};

        if limit == 0 {
            return 0;
        }
        let lower = after.as_ref().map_or(Unbounded, Excluded);
        if fields.is_empty() {
            return self
                .state
                .documents
                .range_from(lower)
                .visit_page(limit, |id, _| visitor(id, &[]));
        }
        let null = Value::Null;
        let mut values = vec![&null; fields.len()];
        self.visit_layouts(after, limit, fields, |id, stored, layout| {
            layout.project(stored, &null, &mut values);
            visitor(id, &values)
        })
    }

    fn visit_layouts<'a>(
        &'a self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
        mut visit: impl FnMut(DocId, &'a MemoryDocumentRow, &ProjectedLayout) -> bool,
    ) -> usize {
        use std::ops::Bound::{Excluded, Unbounded};

        if limit == 0 {
            return 0;
        }
        let mut projection = self.projections.page(&self.state, fields);
        let lower = after.as_ref().map_or(Unbounded, Excluded);
        let mut rows = self.state.documents.range_from(lower);
        if fields.is_empty() || self.state.layouts.is_uniform() {
            // Resolve only after the first row. Empty and exhausted pages must
            // not compile a layout. The immutable state pins it across reentry.
            let Some((&id, first)) = rows.next() else {
                return 0;
            };
            let layout = projection.layout(first.layout_id);
            if !visit(id, first, layout) {
                return 1;
            }
            return 1 + rows.visit_page(limit - 1, |id, stored| visit(id, stored, layout));
        }
        rows.visit_page(limit, |id, stored| {
            visit(id, stored, projection.layout(stored.layout_id))
        })
    }

    pub(super) fn visit_shared_rows(
        &self,
        after: Option<DocId>,
        limit: usize,
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, SharedRowInput<'_>) -> bool,
    ) -> usize {
        self.visit_layouts(after, limit, fields, |id, stored, layout| {
            let input = SharedRowInput(SharedRowSource::Borrowed(&stored.values, &layout.slots));
            visitor(id, input)
        })
    }

    pub(super) fn visit_fields_multi_ref_with_presence(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
        visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) {
        let null = Value::Null;
        let mut values = vec![&null; fields.len()];
        let mut projection = self.projections.page(&self.state, fields);

        if should_merge_projected_scan(doc_ids, self.state.documents.len()) {
            self.visit_merge_scan(doc_ids, &mut projection, &null, &mut values, visitor);
            return;
        }

        for doc_id in doc_ids {
            let stored = self.state.documents.get(*doc_id);
            project_stored(
                stored,
                stored.map(|stored| projection.layout(stored.layout_id)),
                &null,
                &mut values,
            );
            if !visitor(*doc_id, stored.is_some(), &values) {
                return;
            }
        }
    }

    pub(super) fn shared_fields(
        &self,
        doc_ids: &[DocId],
        fields: &[&str],
    ) -> Vec<Option<SharedDocumentRow>> {
        let mut projection = self.projections.page(&self.state, fields);
        doc_ids
            .iter()
            .map(|doc_id| {
                let stored = self.state.documents.get(*doc_id)?;
                Some(SharedDocumentRow::new(
                    stored.values.clone(),
                    projection.layout(stored.layout_id).slots.clone(),
                ))
            })
            .collect()
    }

    fn visit_merge_scan<'a>(
        &'a self,
        doc_ids: &[DocId],
        projection: &mut ProjectionPage<'_>,
        null: &'a Value,
        values: &mut [&'a Value],
        visitor: &mut dyn FnMut(DocId, bool, &[&Value]) -> bool,
    ) {
        let mut documents = self
            .state
            .documents
            .range_from(std::ops::Bound::Included(&doc_ids[0]));
        let mut current = documents.next();
        for doc_id in doc_ids {
            while current.is_some_and(|(stored_id, _)| stored_id < doc_id) {
                current = documents.next();
            }
            let stored = match current {
                Some((stored_id, stored)) if stored_id == doc_id => Some(stored),
                _ => None,
            };
            project_stored(
                stored,
                stored.map(|stored| projection.layout(stored.layout_id)),
                null,
                values,
            );
            if !visitor(*doc_id, stored.is_some(), values) {
                return;
            }
        }
    }
}

pub(super) fn should_merge_projected_scan(doc_ids: &[DocId], document_count: usize) -> bool {
    let Some((&first, &last)) = doc_ids.first().zip(doc_ids.last()) else {
        return false;
    };
    if doc_ids.len() < 2 || !doc_ids.windows(2).all(|pair| pair[0] <= pair[1]) {
        return false;
    }
    let probe_budget = (doc_ids.len() as u128).saturating_mul(8);
    let id_span = u128::from(last)
        .saturating_sub(u128::from(first))
        .saturating_add(1);
    id_span <= probe_budget || probe_budget >= document_count as u128
}

#[derive(Debug)]
struct ProjectedLayout {
    slots: SharedDocumentProjection,
    complete: bool,
}

impl ProjectedLayout {
    fn compile(layout: &[String], fields: &[String]) -> Self {
        let slots: Vec<usize> = fields
            .iter()
            .map(|field| {
                layout
                    .binary_search_by(|stored| stored.as_str().cmp(field.as_str()))
                    .unwrap_or(MISSING_SHARED_SLOT)
            })
            .collect();
        Self {
            complete: slots.iter().all(|slot| *slot != MISSING_SHARED_SLOT),
            slots: SharedDocumentProjection::new(slots),
        }
    }

    fn project<'a>(
        &self,
        stored: &'a MemoryDocumentRow,
        null: &'a Value,
        values: &mut [&'a Value],
    ) {
        let row = stored.values.as_slice();
        let slots = values.iter_mut().zip(self.slots.iter());
        if self.complete {
            for (value, &slot) in slots {
                *value = &row[slot];
            }
        } else {
            for (value, &slot) in slots {
                *value = if slot == MISSING_SHARED_SLOT {
                    null
                } else {
                    &row[slot]
                };
            }
        }
    }
}

fn project_stored<'a>(
    stored: Option<&'a MemoryDocumentRow>,
    projection: Option<&ProjectedLayout>,
    null: &'a Value,
    values: &mut [&'a Value],
) {
    if let (Some(stored), Some(projection)) = (stored, projection) {
        projection.project(stored, null, values);
    } else {
        values.fill(null);
    }
}
