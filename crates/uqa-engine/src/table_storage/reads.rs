//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind public table queries to their transaction and retain unscoped execution and mutation views.

use uqa_execution::query::document_changes::DocumentChanges;
use uqa_execution::query::document_projection::{
    materialize_tuple_fields_with_headers, TupleHeaders,
};

use crate::{Engine, TableState};
use std::sync::Arc;
use uqa_sql::schema::columns::SystemAttribute;
use uqa_sql::SQLError;
use uqa_storage::{document_store::Document, InvertedIndex};

/// A vector registration in the selected table snapshot.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct VectorFieldSpec {
    pub field: uqa_core::FieldName,
    pub dimensions: u32,
    pub index: uqa_storage::VectorIndexSpec,
}

impl Engine {
    /// The text fields registered for full-text search, including empty indexes.
    pub fn full_text_fields(&self, table: &str) -> Result<Vec<uqa_core::FieldName>, SQLError> {
        self.with_direct_table_read(table, |_, _, state| Ok(state.fts_fields()))
    }

    /// Inspect the selected index handles without scoring documents or loading postings.
    pub fn vector_field_specs(&self, table: &str) -> Result<Vec<VectorFieldSpec>, SQLError> {
        self.with_direct_table_read(table, |_, _, state| {
            state
                .vector_indexes
                .read()
                .iter()
                .map(|(field, handle)| {
                    let index = handle.physical_configuration().ok_or_else(|| {
                        SQLError::Internal(format!(
                            "no physical configuration for vector field {field:?}"
                        ))
                    })?;
                    Ok(VectorFieldSpec {
                        field: field.clone(),
                        dimensions: handle.dimensions(),
                        index,
                    })
                })
                .collect()
        })
    }

    pub(crate) fn with_direct_table_read<R>(
        &self,
        name: &str,
        read: impl FnOnce(&Self, &str, &Arc<TableState>) -> Result<R, SQLError>,
    ) -> Result<R, SQLError> {
        self.with_direct_table_query(name, true, read)
    }

    pub(crate) fn with_direct_table_query<R>(
        &self,
        name: &str,
        read_only: bool,
        query: impl FnOnce(&Self, &str, &Arc<TableState>) -> Result<R, SQLError>,
    ) -> Result<R, SQLError> {
        self.with_direct_query_snapshot(
            read_only,
            |engine| {
                let binding = engine.bind_query_table_read(name)?;
                query(engine, &binding.name, &binding.value)
            },
            std::convert::identity,
        )
    }

    /// Bind retained table state and its relation lock within the caller's existing statement.
    pub(crate) fn bind_query_table_read(
        &self,
        name: &str,
    ) -> Result<uqa_execution::row_locks::binding::RelationBinding<Arc<TableState>>, SQLError> {
        let resolve = || {
            let Some(name) = self.try_resolve_query_table_name(name).map_err(|error| {
                uqa_execution::storage_errors::storage_error("resolve direct read table", &error)
            })?
            else {
                return Ok(None);
            };
            let table = self.require_query_table(&name)?;
            Ok(Some(uqa_execution::row_locks::binding::RelationBinding {
                name,
                object_id: Some(table.object_id()),
                value: table,
            }))
        };
        // Attached physical readers already retain their source view and have no logical frame whose locks this call could own.
        let binding = if self.query_table_snapshots.is_some() || self.transaction_depth() == 0 {
            resolve()?
        } else {
            uqa_execution::query::table_read::bind_direct_table_read(self, resolve)?
        };
        binding.ok_or_else(|| SQLError::UnknownTable(name.to_string()))
    }

    pub fn get_document(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<Option<Document>, SQLError> {
        self.with_direct_table_read(table, |engine, name, table| {
            if let Some(read) = engine.serializable_table_state_read(table)? {
                read.observe_row(doc_id)?;
            }
            engine.materialized_document_from_state(
                name,
                table,
                doc_id,
                [SystemAttribute::InsertingTransaction],
            )
        })
    }

    pub(crate) fn get_live_document(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<Option<Document>, SQLError> {
        let state = self.require_table(table)?;
        self.materialized_document_from_state(
            table,
            &state,
            doc_id,
            [SystemAttribute::InsertingTransaction],
        )
    }

    pub(crate) fn get_raw_live_document(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<Option<Document>, SQLError> {
        let state = self.require_table(table)?;
        self.raw_command_visible_document(table, &state, doc_id)
            .map(|document| document.map(uqa_storage::StoredDocument::into_fields))
    }

    pub(crate) fn get_query_document(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<Option<Document>, SQLError> {
        let state = self.require_query_table(table)?;
        self.materialized_document_from_state(
            table,
            &state,
            doc_id,
            SystemAttribute::ROW_ATTRIBUTES,
        )
    }

    fn materialized_document_from_state(
        &self,
        name: &str,
        table: &TableState,
        doc_id: uqa_core::DocId,
        attributes: impl IntoIterator<Item = SystemAttribute>,
    ) -> Result<Option<Document>, SQLError> {
        let mut document = self.raw_command_visible_document(name, table, doc_id)?;
        if let Some(document) = document.as_mut() {
            let columns = table.columns.read();
            crate::generated::materialize_virtual_generated_columns(
                self,
                &columns,
                document.fields_mut(),
            )?;
            materialize_tuple_fields_with_headers(
                document,
                &columns,
                attributes,
                TupleHeaders::Live(table, &self.query_retention_control()?),
            )?;
        }
        Ok(document.map(uqa_storage::StoredDocument::into_fields))
    }

    fn with_text_index<R>(
        &self,
        table: &str,
        read: impl FnOnce(&Self, &dyn InvertedIndex) -> Result<R, SQLError>,
    ) -> Result<R, SQLError> {
        self.with_direct_table_read(table, |engine, _, table| {
            let index = table.inverted_index.read();
            let index = uqa_execution::serializable::text::ObservedTextIndex::new(
                index.as_ref(),
                engine.serializable_table_state_read(table)?,
                table.columns.snapshot(),
            );
            read(engine, &index)
        })
    }

    /// Count documents retained by the table's text index in the selected transaction view.
    pub fn document_count(&self, table: &str) -> Result<u64, SQLError> {
        self.with_text_index(table, |_, index| {
            index.doc_count().map_err(|error| {
                uqa_execution::storage_errors::storage_error("read indexed document count", &error)
            })
        })
    }

    /// Count documents containing an exact, already analyzed index term.
    pub fn term_doc_freq(&self, table: &str, field: &str, term: &str) -> Result<u64, SQLError> {
        self.with_text_index(table, |engine, index| {
            uqa_storage::inverted_index::term_document_frequency(
                index,
                field,
                term,
                &engine.query_retention_control()?,
            )
            .map_err(|error| {
                uqa_execution::storage_errors::storage_error("read term document frequency", &error)
            })
        })
    }

    /// Apply the field's search analyzer once and return document frequencies
    /// in emitted order, including duplicate terms and terms with no postings.
    pub fn query_term_doc_freqs(
        &self,
        table: &str,
        field: &str,
        query: &str,
    ) -> Result<Vec<(String, u64)>, SQLError> {
        self.with_text_index(table, |engine, index| {
            uqa_storage::inverted_index::query_term_document_frequencies(
                index,
                field,
                query,
                &engine.query_retention_control()?,
            )
            .map_err(|error| {
                uqa_execution::storage_errors::storage_error(
                    "read query term document frequencies",
                    &error,
                )
            })
        })
    }

    /// All document ids in the caller's selected transaction view.
    pub fn table_doc_ids(&self, table: &str) -> Result<Vec<uqa_core::DocId>, SQLError> {
        self.with_direct_table_read(table, |engine, name, table| {
            if let Some(read) = engine.serializable_table_state_read(table)? {
                read.observe_scan()?;
            }
            engine.table_doc_ids_from_state(name, table)
        })
    }

    pub(crate) fn query_table_doc_ids(
        &self,
        table: &str,
    ) -> Result<Vec<uqa_core::DocId>, SQLError> {
        let Some(t) = self
            .try_query_table(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        self.table_doc_ids_from_state(table, &t)
    }

    /// All current document ids for schema mutation and validation. Unlike the SELECT-facing path, DDL must inspect rows committed after a fixed transaction snapshot was acquired.
    pub(crate) fn live_table_doc_ids(&self, table: &str) -> Result<Vec<uqa_core::DocId>, SQLError> {
        let Some(t) = self.try_table(table).map_err(|error| {
            SQLError::Internal(format!("resolve live table `{table}`: {error}"))
        })?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        self.table_doc_ids_from_state(table, &t)
    }

    fn table_doc_ids_from_state(
        &self,
        table: &str,
        state: &crate::TableState,
    ) -> Result<Vec<uqa_core::DocId>, SQLError> {
        let doc_ids = state
            .document_store
            .read()
            .doc_ids()
            .map_err(|error| SQLError::Internal(format!("read document ids: {error}")))?;
        let Some(changes) = self.command_overlay_changes(table)? else {
            return Ok(doc_ids);
        };
        let mut visible = doc_ids
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        for change in changes.changes() {
            let (doc_id, present) = change.map_err(|error| {
                SQLError::Internal(format!("read command-visible ids: {error}"))
            })?;
            if present {
                visible.insert(doc_id);
            } else {
                visible.remove(&doc_id);
            }
        }
        Ok(visible.into_iter().collect())
    }

    /// An estimate of the rows a read of `table` sees: the rows of the table the read selects, and each row the running commands staged for it as if it added one. Unlike [`Self::table_doc_count`] it reads no changed row, so its cost does not grow with the changes a read merges.
    pub(crate) fn table_row_estimate(&self, table: &str) -> Result<u64, SQLError> {
        let Some(t) = self
            .try_query_table(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        let stored = t.stored_document_count()?;
        Ok(stored.saturating_add(self.command_overlay_row_bound(table)?))
    }

    pub(crate) fn table_doc_count(&self, table: &str) -> Result<u64, SQLError> {
        let Some(t) = self
            .try_query_table(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        let mut count = t.stored_document_count()?;
        let Some(changes) = self
            .command_overlay_changes(table)?
            .filter(DocumentChanges::has_changes)
        else {
            return Ok(count);
        };
        let store = t.document_store.read();
        for change in changes.changes() {
            let (doc_id, present) = change.map_err(|error| {
                SQLError::Internal(format!("read command-visible document count: {error}"))
            })?;
            let persisted = store.contains_doc_id(doc_id).map_err(|error| {
                SQLError::Internal(format!("read command-visible document count: {error}"))
            })?;
            match (persisted, present) {
                (false, true) => {
                    count = count
                        .checked_add(1)
                        .ok_or_else(|| SQLError::Internal("document count exceeds u64".into()))?;
                }
                (true, false) => {
                    count = count
                        .checked_sub(1)
                        .ok_or_else(|| SQLError::Internal("document count underflow".into()))?;
                }
                _ => {}
            }
        }
        Ok(count)
    }
}
