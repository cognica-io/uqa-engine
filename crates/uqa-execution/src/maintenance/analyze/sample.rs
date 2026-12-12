//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Iterate the same heap snapshots or reservoir rows for every derived statistic.

use super::{
    reservoir::ReservoirSample,
    values::{AnalyzeSource, ROW_BATCH},
};
use crate::mutation::constraints::index_keys::IndexExpressionContext;
use std::sync::Arc;
use uqa_core::{memory::OwnedMap, DocId, Value};
use uqa_sql::SQLError;
use uqa_storage::{
    document_store::{read_selected_field, Document},
    read_control::StorageReadControl,
    DocumentStore, StorageBackendError,
};

#[derive(Clone, Copy)]
pub enum AnalyzeSample<'a> {
    All(&'a [Arc<dyn DocumentStore>]),
    Reservoir(&'a ReservoirSample<'a>),
}

impl AnalyzeSample<'_> {
    fn visit(
        self,
        reads: &StorageReadControl,
        mut row: impl FnMut(&dyn DocumentStore, DocId) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        match self {
            Self::All(stores) => {
                for store in stores {
                    let source = AnalyzeSource {
                        store: Arc::clone(store),
                        sample: None,
                    };
                    source.visit_id_batches(
                        ROW_BATCH,
                        reads.cancellation(),
                        reads.production_control(),
                        |ids| {
                            for &id in ids {
                                row(store.as_ref(), id)?;
                            }
                            Ok(())
                        },
                    )?;
                }
                Ok(())
            }
            Self::Reservoir(sample) => {
                for (index, store) in sample.stores.iter().enumerate() {
                    for id in sample.relation_ids(index) {
                        row(store.as_ref(), id)?;
                    }
                }
                Ok(())
            }
        }
    }

    pub(super) fn visit_rows(
        self,
        table: &str,
        expressions: IndexExpressionContext<'_>,
        reads: &StorageReadControl,
        include: impl Fn(&str) -> bool,
        mut visit: impl FnMut(&Document) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let declared = expressions
            .catalog
            .index_key_columns(table, &expressions.control)?
            .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
        let fields: Vec<_> = declared
            .iter()
            .map(|column| &column.name)
            .filter(|name| include(name))
            .collect();
        self.visit(reads, |store, id| {
            expressions.control.check()?;
            if declared.is_empty() {
                let page = store
                    .get_stored_many_controlled(&[id], reads)
                    .map_err(storage)?;
                if let Some(row) = &page[0] {
                    visit(row.fields())?;
                }
            } else {
                let mut document = Document::new();
                let mut memory = reads.memory().empty_reservation();
                for &field in &fields {
                    if let Some(value) =
                        read_selected_field(store, id, field, reads).map_err(storage)?
                    {
                        memory.grow(OwnedMap::<String, Value>::entry_bytes())?;
                        memory.grow(field.len())?;
                        let (value, lease) = value.into_parts();
                        memory.absorb(lease);
                        document.insert(field.clone(), value);
                    }
                }
                visit(&document)?;
            }
            Ok(())
        })
    }
}

fn storage(error: StorageBackendError) -> SQLError {
    uqa_sql::catalog::errors::storage_error("ANALYZE sample", &error)
}
