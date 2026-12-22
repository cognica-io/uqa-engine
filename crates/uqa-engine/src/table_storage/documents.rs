//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Document lookup, conflict probing, mutation, rewrite, and deletion.

use super::{
    document_store_read_error, document_store_write_error, Arc, BTreeMap, DocId, Document, Engine,
    FieldName, SQLError, TableState, Value,
};
use uqa_execution::cumulative::relations::HeapChange;
use uqa_execution::mutation::staging::{TupleRetirement, UpdatePlacement};
use uqa_execution::query::document_projection::{
    materialize_tuple_fields_with_headers, TableDocumentProjection, TupleHeaders,
};
use uqa_execution::row_locks::tuple_headers::TupleHeaderOperation;
use uqa_sql::schema::columns::SystemAttribute;
use uqa_storage::mvcc::{MultiXactMember, MultiXactStatus, TupleVersionMark};
use uqa_storage::{DocumentMetadata, DocumentStore, StoredDocument};

mod exact_lookup;
mod overlay;
mod tuple_keys;

#[derive(Clone, Copy)]
enum DocumentDeletion {
    Direct,
    Prepared { index_text: bool },
}

#[derive(Clone, Copy)]
pub(crate) struct RetiredDocument {
    pub(crate) header: DocumentMetadata,
    xid: std::num::NonZeroU32,
}

impl Engine {
    pub(super) fn raw_command_visible_document(
        &self,
        table: &str,
        state: &TableState,
        doc_id: DocId,
    ) -> Result<Option<StoredDocument>, SQLError> {
        self.read_command_row(
            table,
            state,
            doc_id,
            |row| StoredDocument::with_metadata(row.fields.into_document(), row.metadata),
            |store| store.get_stored(doc_id),
        )
    }

    pub(crate) fn raw_command_visible_metadata(
        &self,
        table: &str,
        state: &TableState,
        doc_id: DocId,
    ) -> Result<Option<DocumentMetadata>, SQLError> {
        self.read_command_row(
            table,
            state,
            doc_id,
            |row| row.metadata,
            |store| store.get_metadata(doc_id),
        )
    }

    /// Count physical presence for indexes and select the command-visible version to retire on update or delete.
    pub(crate) fn document_mutation_source(
        &self,
        table: &str,
        state: &TableState,
        doc_id: DocId,
        header_prepared: bool,
    ) -> Result<(bool, Option<DocumentMetadata>), SQLError> {
        if header_prepared {
            // SQL staging already retired the source before forming OLD and NEW.
            let present = state
                .document_store
                .read()
                .contains_doc_id(doc_id)
                .map_err(|error| document_store_read_error("read existing document", &error))?;
            return Ok((present, None));
        }
        let stored = state
            .document_store
            .read()
            .get_metadata(doc_id)
            .map_err(|error| document_store_read_error("read existing tuple header", &error))?;
        let source = self.command_row_or_else(table, doc_id, |row| row.metadata, || Ok(stored))?;
        Ok((stored.is_some(), source))
    }

    /// Read user fields for a rewrite. The replacement receives its own metadata from the destination table.
    pub(crate) fn get_document_for_mutation(
        &self,
        table: &str,
        doc_id: DocId,
    ) -> Result<Option<Document>, SQLError> {
        Ok(self
            .materialized_command_document(table, doc_id)?
            .map(StoredDocument::into_fields))
    }

    fn materialized_command_document(
        &self,
        table: &str,
        doc_id: DocId,
    ) -> Result<Option<StoredDocument>, SQLError> {
        let state = self.require_table(table)?;
        let mut document = self.raw_command_visible_document(table, &state, doc_id)?;
        if let Some(document) = document.as_mut() {
            crate::generated::materialize_virtual_generated_columns(
                &state.columns.read(),
                document.fields_mut(),
            )?;
        }
        Ok(document)
    }

    pub(crate) fn serialized_tuple_catalog(
        &self,
        table: &TableState,
    ) -> Option<&dyn uqa_storage::CatalogFacade> {
        if table.persistence == uqa_sql::ast::RelationPersistence::Temporary
            || self
                .storage
                .backend
                .as_ref()?
                .identifier_allocator()
                .is_some()
        {
            return None;
        }
        self.storage.catalog.as_deref()
    }

    pub(crate) fn put_document_version(
        &self,
        state: &TableState,
        store: &mut dyn DocumentStore,
        id: DocId,
        row: StoredDocument,
        unused: Option<uqa_storage::document_store::identifiers::DocumentIdNamespace>,
    ) -> Result<(), SQLError> {
        let metadata = row.metadata();
        let control = self.query_retention_control()?;
        self.storage
            .install_document(state, id, metadata, None, &control, || {
                match unused {
                    Some(namespace) => store.put_stored_unused(id, row, namespace),
                    None => store.put_stored(id, row),
                }
                .map_err(|error| document_store_write_error(&error))
            })?;
        if let (Some(catalog), Some(location)) = (
            self.serialized_tuple_catalog(state),
            metadata.tuple_location(),
        ) {
            state
                .document_id_namespace()
                .publish_tuple_location(catalog, location, &control)
                .map_err(|error| document_store_write_error(&error))?;
        }
        Ok(())
    }

    pub(crate) fn allocate_document_version(
        &self,
        name: &str,
        table: &crate::TableState,
    ) -> Result<DocumentMetadata, SQLError> {
        let xid = self.tuple_version_xid()?;
        let location = self.allocate_tuple_location(name, table)?;
        let command = uqa_execution::mutation::statement_end::tuple_write_command(
            &self.transaction_command_counter(),
        )?;
        Ok(DocumentMetadata::with_tuple_xmin(xid)
            .with_tuple_location(location)
            .with_tuple_command_id(command))
    }

    pub(crate) fn prepare_document_write_version(
        &self,
        table: &str,
        state: &TableState,
        doc_id: DocId,
        source: Option<DocumentMetadata>,
        document: &Document,
    ) -> Result<(DocumentMetadata, Option<RetiredDocument>, HeapChange), SQLError> {
        let mut header = self.allocate_document_version(table, state)?;
        let Some(source) = source else {
            return Ok((header, None, HeapChange::Insert));
        };
        let update = TupleRetirement::Update {
            old: None,
            new: document,
            header: &mut header,
        };
        let retirement =
            self.retire_document_version(table, state, doc_id, source, update, None)?;
        let previous = self.previous_tuple(table, state, doc_id)?;
        let placement = UpdatePlacement::replacement(
            self.constraint_execution_context(),
            table,
            source,
            document,
            header,
            |field, current| previous.field_changed(field, &Value::Null, current),
            |compare| previous.compare(compare),
        )?;
        Ok((
            placement.position(source, header)?,
            Some(retirement),
            HeapChange::Update(placement),
        ))
    }

    pub(crate) fn retire_document_version(
        &self,
        table: &str,
        state: &TableState,
        doc_id: DocId,
        source: DocumentMetadata,
        operation: TupleRetirement<'_>,
        retirements: Option<&uqa_storage::mvcc::TupleRetirementCommand>,
    ) -> Result<RetiredDocument, SQLError> {
        let (status, destination) = match operation {
            TupleRetirement::Delete => (MultiXactStatus::Update, None),
            TupleRetirement::Update { old, new, header } => (
                self.tuple_update_status(table, state, doc_id, old, new)?,
                Some(header),
            ),
        };
        let xid = match &destination {
            Some(header) => header.tuple_xmin().ok_or_else(|| {
                SQLError::Internal("replacement tuple has no creating XID".into())
            })?,
            None => self.tuple_version_xid()?,
        };
        let command = uqa_execution::mutation::statement_end::tuple_write_command(
            &self.transaction_command_counter(),
        )?;
        let raw = if source.tuple_xmin().is_some_and(|xmin| {
            self.row_locks
                .owns_visible_tuple_xmin(self.session_id, xmin)
        }) {
            let insertion = source.tuple_command_id().ok_or_else(|| {
                SQLError::Internal(
                    "tuple created in the current transaction has no insertion command".into(),
                )
            })?;
            self.transaction_command_counter().combined_command_id(
                insertion,
                command,
                self.query_retention_control()?.memory(),
            )?
        } else {
            command
        };
        let member = MultiXactMember {
            xid: xid
                .try_into()
                .map_err(|_| SQLError::Internal("zero retiring transaction ID".into()))?,
            status,
        };
        let transition = self.change_document_header(
            table,
            state,
            doc_id,
            source,
            member,
            TupleHeaderOperation::Retire {
                command: raw,
                retirements,
            },
        )?;
        if let (Some(destination), Some(xmax)) = (destination, transition.inherited) {
            *destination = destination.with_tuple_mark(TupleVersionMark {
                xmax,
                retiring_command: None,
            });
        }
        Ok(RetiredDocument {
            header: source.with_tuple_mark(transition.mark),
            xid: member.xid,
        })
    }

    /// Publish the retirement at the row's transactional boundary. Direct memory writes reserve before changing the row and publish only when that change succeeds.
    pub(crate) fn with_heap_retirement<T>(
        &self,
        state: &TableState,
        retired: Option<RetiredDocument>,
        write: impl FnOnce() -> Result<T, SQLError>,
    ) -> Result<T, SQLError> {
        let Some(retired) = retired else {
            return write();
        };
        let location = retired
            .header
            .tuple_location()
            .ok_or_else(|| SQLError::Internal("retired row has no heap address".into()))?;
        let control = self.query_retention_control()?;
        let storage_error =
            |error| uqa_execution::storage_errors::storage_error("publish heap retirement", &error);
        match &state.tuple_versions {
            crate::state::TableTupleVersions::Memory(_) => {
                let mut rows = state
                    .heap_retirements
                    .write_with_control(&control)
                    .map_err(storage_error)?;
                let publish = rows.prepare(location, retired.xid).map_err(storage_error)?;
                let result = write()?;
                publish();
                Ok(result)
            }
            crate::state::TableTupleVersions::Persistent { .. } => {
                let catalog = self.storage.catalog.as_deref().ok_or_else(|| {
                    SQLError::Internal("persistent table has no catalog session".into())
                })?;
                let history = state
                    .tuple_versions
                    .retirement_history(&control)
                    .map_err(storage_error)?;
                let result = write()?;
                uqa_storage::mvcc::HeapRetirementKeys::for_table(state.document_id_namespace())
                    .record(catalog, location, retired.xid, history)
                    .map_err(storage_error)?;
                Ok(result)
            }
        }
    }

    pub(crate) fn get_query_document_metadata(
        &self,
        table: &str,
        doc_id: DocId,
    ) -> Result<Option<DocumentMetadata>, SQLError> {
        let table_state = self.require_query_table(table)?;
        self.raw_command_visible_metadata(table, &table_state, doc_id)
    }

    pub(crate) fn change_document_header(
        &self,
        table: &str,
        state: &TableState,
        doc_id: DocId,
        source: DocumentMetadata,
        member: MultiXactMember,
        operation: TupleHeaderOperation<'_>,
    ) -> Result<uqa_execution::row_locks::tuple_headers::TupleTransition, SQLError> {
        use uqa_execution::row_locks::tuple_headers::{
            MemberState, TupleHeaderSource, TupleHeaderTarget,
        };
        use uqa_execution::storage_errors::storage_error;
        let location = source.tuple_location().ok_or_else(|| {
            SQLError::Internal("selected row version has no physical location".into())
        })?;
        let control = self.query_retention_control()?;
        let target = TupleHeaderTarget {
            marks: self
                .storage
                .tuple_mark_writer(&state.tuple_versions)
                .map_err(|error| storage_error("open tuple headers", &error))?,
            groups: self
                .storage
                .multi_xacts()
                .map_err(|error| storage_error("open MultiXact directory", &error))?,
            table: state.document_id_namespace(),
            location,
        };
        target.apply(
            TupleHeaderSource::from_row(doc_id, source),
            member,
            operation,
            &control,
            |previous| {
                if self
                    .row_locks
                    .owns_visible_tuple_xmin(self.session_id, previous.xid.get())
                {
                    return Ok(MemberState::Current);
                }
                if self.row_locks.transaction_in_progress(previous.xid)? {
                    return Ok(MemberState::Running);
                }
                if previous.status.is_update()
                    && !source.tuple_xmin().is_some_and(|xid| {
                        self.row_locks.owns_visible_tuple_xmin(self.session_id, xid)
                    })
                {
                    let latest = self.committed_document_metadata(table, state, doc_id)?;
                    if latest.and_then(DocumentMetadata::tuple_location) != Some(location) {
                        return Ok(MemberState::CommittedUpdate);
                    }
                }
                Ok(MemberState::Finished)
            },
        )
    }

    pub(crate) fn row_wait_target(
        &self,
        table: &str,
        doc_id: DocId,
    ) -> Result<Option<uqa_execution::row_locks::TupleWaitTarget>, SQLError> {
        use uqa_execution::row_locks::{TupleLockTag, TupleWaitTarget};
        use uqa_sql::catalog::VirtualRelation::{PgAttribute, PgClass, PgNamespace};
        if let Some(state) = self.query_table_for_read(table)? {
            let metadata = self.raw_command_visible_metadata(table, &state, doc_id)?;
            return Ok(metadata.and_then(|metadata| {
                Some(TupleWaitTarget::Stored(TupleLockTag {
                    relation: state.relation_oids().relation,
                    location: metadata.tuple_location()?,
                }))
            }));
        }
        let catalog = uqa_sql::catalog::VirtualRelation::from_qualified_name(table)
            .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
        if matches!(catalog, PgNamespace | PgClass | PgAttribute) {
            let snapshot = self.catalog_read_view();
            if let Some(location) = snapshot.projected_tuple_location(catalog, doc_id)? {
                return Ok(Some(TupleWaitTarget::Stored(TupleLockTag {
                    relation: u32::try_from(catalog.oid()).expect("catalog relation OID"),
                    location,
                })));
            }
        }
        Ok(Some(TupleWaitTarget::Catalog {
            relation: u32::try_from(catalog.oid()).expect("catalog relation OID"),
            row: doc_id,
        }))
    }

    /// Resolve the shared storage name before moving a recheck to a reader with its own namespace.
    fn shared_table_read(
        &self,
        table: &str,
    ) -> Result<Option<(&dyn uqa_storage::PersistentStorageProvider, String)>, SQLError> {
        let Some(provider) = self.storage.provider.as_deref() else {
            return Ok(None);
        };
        let canonical = match self
            .try_table_with_name(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        {
            Some((_, state))
                if state.persistence == uqa_sql::ast::RelationPersistence::Temporary =>
            {
                return Ok(None)
            }
            Some((canonical, _)) => canonical,
            None => table.to_owned(),
        };
        Ok(Some((provider, canonical)))
    }

    /// Recheck a shared tuple at its latest committed version and a session-private tuple in its owning session.
    pub(crate) fn get_committed_document(
        &self,
        table: &str,
        doc_id: DocId,
    ) -> Result<Option<StoredDocument>, SQLError> {
        self.read_committed_row(
            table,
            doc_id,
            || self.materialized_command_document(table, doc_id),
            |canonical, store| {
                let mut document = store.get_stored(doc_id).map_err(|error| {
                    document_store_read_error("read latest committed document", &error)
                })?;
                if let Some(document) = document.as_mut() {
                    let state = self.require_table(canonical)?;
                    crate::generated::materialize_virtual_generated_columns(
                        &state.columns.read(),
                        document.fields_mut(),
                    )?;
                }
                Ok(document)
            },
        )
    }

    pub(crate) fn committed_document_metadata(
        &self,
        table: &str,
        state: &TableState,
        doc_id: DocId,
    ) -> Result<Option<DocumentMetadata>, SQLError> {
        self.read_committed_row(
            table,
            doc_id,
            || self.raw_command_visible_metadata(table, state, doc_id),
            |_, store| {
                store.get_metadata(doc_id).map_err(|error| {
                    document_store_read_error("read latest committed tuple header", &error)
                })
            },
        )
    }

    fn read_committed_row<T>(
        &self,
        table: &str,
        doc_id: DocId,
        local: impl FnOnce() -> Result<Option<T>, SQLError>,
        shared: impl FnOnce(&str, &dyn DocumentStore) -> Result<Option<T>, SQLError>,
    ) -> Result<Option<T>, SQLError> {
        let Some((provider, canonical)) = self.shared_table_read(table)? else {
            return local();
        };
        let session = provider.open_session().map_err(|error| {
            SQLError::Internal(format!(
                "open independent session to recheck `{canonical}` row {doc_id}: {error}"
            ))
        })?;
        shared(
            &canonical,
            session.backend.document_store(&canonical).as_ref(),
        )
    }

    /// Re-evaluate a retrieval predicate against the index that owns the rechecked tuple.
    pub(crate) fn committed_retrieval_entries(
        &self,
        table: &str,
        predicate: &uqa_execution::ScalarExpr,
        params: &[uqa_sql::SQLParam],
    ) -> Result<Option<Vec<crate::ScoredEntry>>, SQLError> {
        self.with_committed_retrieval(table, |session, table| {
            crate::operator_tree_bridge::run_optimised(session, table, Some(predicate), params)
        })
    }

    pub(crate) fn with_committed_retrieval<R>(
        &self,
        table: &str,
        read: impl FnOnce(&Engine, &str) -> Result<R, SQLError>,
    ) -> Result<R, SQLError> {
        let Some((_, canonical)) = self.shared_table_read(table)? else {
            return read(self, table);
        };
        let session = self.new_internal_read_session().map_err(|error| {
            SQLError::Internal(format!(
                "open independent session to recheck retrieval on `{table}`: {error}"
            ))
        })?;
        read(&session, &canonical)
    }

    /// Execute one raw KNN leaf against the latest committed vector-index state for a tuple-local hierarchy recheck.
    pub(crate) fn committed_knn_entries(
        &self,
        table: &str,
        field: &str,
        query_vector: &[f32],
        top_k: usize,
    ) -> Result<Vec<crate::ScoredEntry>, SQLError> {
        self.with_committed_retrieval(table, |session, table| {
            session.knn_search_leaf(
                table,
                field,
                query_vector,
                top_k,
                self.runtime.diagnostics.capture().as_ref(),
            )
        })
    }

    /// Fetch complete physical documents while materializing only the virtual generated or storage-owned tuple columns named by `projection`; projected execution paths use this boundary so unrelated virtual expressions remain deferred.
    pub(crate) fn get_documents_with_materialized_projection(
        &self,
        table: &str,
        doc_ids: &[DocId],
        projection: &[String],
    ) -> Result<BTreeMap<DocId, Document>, SQLError> {
        let t = self.require_table(table)?;
        let columns = t.columns.read().clone();
        let mut documents = t
            .document_store
            .read()
            .get_stored_many(doc_ids)
            .map_err(|error| {
                document_store_read_error("read generated document projection", &error)
            })?;
        if let Some(changes) = self.command_overlay_changes(table)? {
            for doc_id in doc_ids {
                if !changes.contains_change(*doc_id).map_err(|error| {
                    document_store_read_error("read private generated document projection", &error)
                })? {
                    continue;
                }
                if let Some(document) = changes.get_stored(*doc_id).map_err(|error| {
                    document_store_read_error("read private generated document projection", &error)
                })? {
                    documents.insert(*doc_id, document);
                } else {
                    documents.remove(doc_id);
                }
            }
        }
        let attributes = SystemAttribute::ROW_ATTRIBUTES.map(|attribute| {
            projection
                .iter()
                .any(|name| name == attribute.name())
                .then_some(attribute)
        });
        let control = self.query_retention_control()?;
        for document in documents.values_mut() {
            crate::generated::materialize_projected_virtual_generated_columns(
                &columns,
                document.fields_mut(),
                projection,
            )?;
            materialize_tuple_fields_with_headers(
                document,
                &columns,
                attributes.into_iter().flatten(),
                TupleHeaders::Live(&*t, &control),
            )?;
        }
        Ok(documents
            .into_iter()
            .map(|(doc_id, document)| (doc_id, document.into_fields()))
            .collect())
    }

    pub(crate) fn bind_query_document_projection(
        &self,
        table: &str,
    ) -> Result<TableDocumentProjection, SQLError> {
        let table_state = self.require_query_table(table)?;
        let columns = table_state.columns.snapshot();
        let changes = self.command_overlay_changes(table)?;
        Ok(TableDocumentProjection::new(table_state, columns, changes)
            .with_read_control(self.query_retention_control()?))
    }

    pub(crate) fn get_query_document_fields_multi(
        &self,
        table: &str,
        doc_ids: &[DocId],
        fields: &[&str],
    ) -> Result<BTreeMap<DocId, Vec<Value>>, SQLError> {
        self.bind_query_document_projection(table)?
            .read_fields(doc_ids, fields)
    }

    pub(crate) fn get_document_fields(
        &self,
        table: &str,
        doc_ids: &[DocId],
        field: &str,
    ) -> Result<BTreeMap<DocId, Value>, SQLError> {
        let rows = self.get_query_document_fields_multi(table, doc_ids, &[field])?;
        let mut out = BTreeMap::new();
        for (doc_id, mut values) in rows {
            if values.len() != 1 {
                return Err(SQLError::Internal(format!(
                    "read document field returned {} projected values for document {doc_id}; expected 1",
                    values.len()
                )));
            }
            out.insert(doc_id, values.remove(0));
        }
        Ok(out)
    }

    /// Apply per-column updates to an existing document. Mirrors the
    /// `DO UPDATE SET col = expr` branch of an ON CONFLICT clause.
    /// Returns whether the row was updated; `Ok(false)` when the
    /// document no longer exists. Storage write failures surface as
    /// `Err` so the enclosing transaction rolls back instead of
    /// committing a delete whose re-insert never happened.
    pub fn update_document_fields(
        &self,
        table: &str,
        doc_id: DocId,
        updates: BTreeMap<String, Value>,
        vectors: BTreeMap<String, Vec<f32>>,
    ) -> Result<bool, SQLError> {
        let vector_values = vectors
            .into_iter()
            .map(|(field, vector)| (field, vec![vector]))
            .collect();
        self.update_document_fields_with_vector_values(table, doc_id, updates, vector_values)
    }

    pub fn update_document_fields_with_vector_values(
        &self,
        table: &str,
        doc_id: DocId,
        updates: BTreeMap<String, Value>,
        vectors: BTreeMap<String, Vec<Vec<f32>>>,
    ) -> Result<bool, SQLError> {
        let columns = updates.keys().cloned().collect::<Vec<_>>();
        let strength =
            uqa_execution::query::locking::context::update_lock_strength(self, table, &columns);
        self.with_evaluating_row_write_transaction(table, doc_id, strength, |engine| {
            engine.update_document_fields_with_vector_values_inner(table, doc_id, updates, vectors)
        })
    }

    pub(super) fn update_document_fields_with_vector_values_inner(
        &self,
        table: &str,
        doc_id: DocId,
        updates: BTreeMap<String, Value>,
        vectors: BTreeMap<String, Vec<Vec<f32>>>,
    ) -> Result<bool, SQLError> {
        let Some(t) = self
            .try_table(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        if let Some(read) = self.serializable_table_state_read(&t)? {
            read.observe_row(doc_id)?;
        }
        let Some(mut doc) = t
            .document_store
            .read()
            .get(doc_id)
            .map_err(|error| document_store_read_error("read document for update", &error))?
        else {
            return Ok(false);
        };
        self.validate_vector_values(table, &vectors)?;
        for (k, v) in updates {
            doc.insert(k, v);
        }
        let mut replacement_vectors = Self::document_vector_values(&t, &doc)?;
        for (field, values) in vectors {
            replacement_vectors.insert(field, values);
        }
        // Each index's replacement path validates/stages before publishing.
        // Never delete the old row/index state first: an analyzer or backend
        // failure must leave the prior version queryable.
        self.add_document_with_vector_values_inner(
            table,
            doc_id,
            doc,
            replacement_vectors,
            uqa_execution::mutation::publication::InsertedIdentity::Unknown,
        )?;
        Ok(true)
    }

    /// Apply field-level updates to the current command-visible row.
    /// Callers must only use this path when constraints and
    /// referential actions do not need the old or complete new row.
    pub fn patch_document_fields(
        &self,
        table: &str,
        doc_id: DocId,
        updates: &BTreeMap<String, Value>,
        vectors: &BTreeMap<String, Vec<f32>>,
    ) -> Result<bool, SQLError> {
        let vector_values: BTreeMap<String, Vec<Vec<f32>>> = vectors
            .iter()
            .map(|(field, vector)| (field.clone(), vec![vector.clone()]))
            .collect();
        self.patch_document_fields_with_vector_values(table, doc_id, updates, &vector_values)
    }

    pub fn patch_document_fields_with_vector_values(
        &self,
        table: &str,
        doc_id: DocId,
        updates: &BTreeMap<String, Value>,
        vectors: &BTreeMap<String, Vec<Vec<f32>>>,
    ) -> Result<bool, SQLError> {
        let columns = updates.keys().cloned().collect::<Vec<_>>();
        let strength =
            uqa_execution::query::locking::context::update_lock_strength(self, table, &columns);
        self.with_evaluating_row_write_transaction(table, doc_id, strength, |engine| {
            engine.patch_document_fields_with_vector_values_inner(table, doc_id, updates, vectors)
        })
    }

    pub(super) fn patch_document_fields_with_vector_values_inner(
        &self,
        table: &str,
        doc_id: DocId,
        updates: &BTreeMap<String, Value>,
        vectors: &BTreeMap<String, Vec<Vec<f32>>>,
    ) -> Result<bool, SQLError> {
        let Some(t) = self
            .try_table(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
        else {
            return Err(SQLError::UnknownTable(table.to_string()));
        };
        if let Some(read) = self.serializable_table_state_read(&t)? {
            read.observe_row(doc_id)?;
        }
        let Some(mut document) = self
            .raw_command_visible_document(table, &t, doc_id)?
            .map(StoredDocument::into_fields)
        else {
            return Ok(false);
        };
        self.validate_vector_values(table, vectors)?;
        for (field, value) in updates {
            if matches!(value, Value::Null) {
                document.remove(field);
            } else {
                document.insert(field.clone(), value.clone());
            }
        }

        let vector_fields = t.vector_indexes.read().keys().cloned().collect::<Vec<_>>();
        let mut replacement_vectors = vectors.clone();
        for field in vector_fields {
            if !updates.contains_key(&field) || replacement_vectors.contains_key(&field) {
                continue;
            }
            let values = match document.get(&field) {
                Some(value) => Self::field_index_vectors(&t, &field, value)?.unwrap_or_default(),
                None => Vec::new(),
            };
            replacement_vectors.insert(field, values);
        }

        // The common replacement path stages text analysis and vector input
        // before publishing and updates the document/value indexes as one
        // logical row version. This avoids the old patch -> remove -> add
        // sequence where an analyzer failure left the stored row changed and
        // its postings deleted in a memory engine.
        self.add_document_with_vector_values_inner(
            table,
            doc_id,
            document,
            replacement_vectors,
            uqa_execution::mutation::publication::InsertedIdentity::Unknown,
        )?;
        Ok(true)
    }

    /// Rewrite one row for SQL `UPDATE`. The caller has already acquired the tuple lock at the strength `update_lock_strength` derived from the changed columns and holds the relation lock, so this path must not re-lock: taking `FOR UPDATE` here would make a non-key update conflict with concurrent `FOR KEY SHARE` holders and publish an inflated mutation strength, both contrary to `PostgreSQL` 18.
    pub(crate) fn rewrite_prepared_document(
        &self,
        table: &str,
        doc_id: DocId,
        document: uqa_execution::mutation::prepared::IndexedDocument<'_>,
        index_fts: bool,
    ) -> Result<(), SQLError> {
        let table_name = self
            .try_resolve_table_name(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
            .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
        let table_state = self
            .try_table(&table_name)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
            .ok_or_else(|| SQLError::UnknownTable(table_name.clone()))?;
        let mut vectors = Self::document_vector_values(&table_state, document.row.fields())?;
        // The SQL row and its tuple metadata are still rewritten. Retain an
        // index only when its actual canonical values match the replacement;
        // comparing document fields alone would miss direct index API writes.
        if !vectors.is_empty() {
            let control = self.query_retention_control()?;
            let indexes = table_state.vector_indexes.read();
            let mut unchanged = Vec::new();
            for (field, values) in &vectors {
                if let Some(index) = indexes.get(field) {
                    let same = index
                        .matches_document_vectors(doc_id, values, &control)
                        .map_err(|error| {
                            uqa_execution::storage_errors::storage_error(
                                "compare document vectors",
                                &error,
                            )
                        })?;
                    if same {
                        unchanged.push(field.clone());
                    }
                }
            }
            for field in unchanged {
                vectors.remove(&field);
            }
        }
        self.with_prepared_row_write_transaction(&table_name, |engine| {
            engine.add_prepared_stored_document_with_vector_values_inner(
                &table_name,
                doc_id,
                document,
                vectors,
                uqa_execution::mutation::publication::InsertedIdentity::Unknown,
                index_fts,
            )
        })
    }

    /// Rewrite a row while a column is being dropped or renamed. The
    /// operation changes field names, not the indexed values: catalog
    /// lifecycle code drops or renames the durable postings afterward.
    /// Maintaining them against the half-updated schema here would replace a
    /// renamed field with NULL before its metadata has moved.
    pub(crate) fn rewrite_document_for_schema_change(
        &self,
        table: &str,
        doc_id: DocId,
        document: Document,
    ) -> Result<(), SQLError> {
        let table_name = self
            .try_resolve_table_name(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
            .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
        let t = self
            .try_table(&table_name)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
            .ok_or_else(|| SQLError::UnknownTable(table_name.clone()))?;
        let vector_fields: Vec<FieldName> = t.vector_indexes.read().keys().cloned().collect();
        let mut vectors: BTreeMap<FieldName, Vec<Vec<f32>>> = BTreeMap::new();
        for field in vector_fields {
            let Some(value) = document.get(&field) else {
                continue;
            };
            if let Some(values) = Self::field_index_vectors(&t, &field, value)? {
                vectors.insert(field, values);
            }
        }
        let mut text_fields: BTreeMap<FieldName, String> = BTreeMap::new();
        for field in t.fts_fields() {
            if let Some(Value::Str(value)) = document.get(&field) {
                text_fields.insert(field, value.clone());
            }
        }
        {
            let mut store = t.document_store.write();
            let metadata = store
                .get_metadata(doc_id)
                .map_err(|err| document_store_read_error("read tuple metadata for schema rewrite", &err))?
                .ok_or_else(|| {
                    SQLError::Internal(format!(
                        "table `{table_name}` listed document {doc_id} for a schema rewrite but omitted its tuple metadata"
                    ))
                })?;
            store
                .put_stored(doc_id, StoredDocument::with_metadata(document, metadata))
                .map_err(|err| document_store_write_error(&err))?;
        }
        uqa_execution::serializable::text::add_document(
            self,
            &table_name,
            t.columns.snapshot(),
            t.inverted_index.write().as_mut(),
            doc_id,
            text_fields,
        )?;
        for (field, index) in t
            .vector_indexes
            .write()
            .live_mut()
            .map_err(|error| {
                uqa_execution::storage_errors::storage_error("write vector registrations", &error)
            })?
            .iter_mut()
        {
            index
                .add_many(doc_id, vectors.remove(field).unwrap_or_default())
                .map_err(|error| SQLError::Internal(format!("index document vector: {error}")))?;
        }
        self.mark_row_write(&table_name, &t, super::DocumentCountChange::Unchanged)
            .map_err(|err| SQLError::Internal(format!("invalidate column stats: {err}")))?;
        self.note_row_changed(&table_name, doc_id)?;
        self.publish_command_document(&table_name, doc_id, None)?;
        Ok(())
    }

    pub fn delete_document(&self, table: &str, doc_id: DocId) -> Result<(), SQLError> {
        self.with_implicit_row_write_transaction(
            table,
            doc_id,
            uqa_sql::ast::LockStrength::ForUpdate,
            |engine| engine.remove_stored_document(table, doc_id, DocumentDeletion::Direct),
        )
    }

    pub(crate) fn delete_prepared_document(
        &self,
        table: &str,
        doc_id: DocId,
        index_text: bool,
    ) -> Result<(), SQLError> {
        self.with_prepared_row_write_transaction(table, |engine| {
            engine.remove_stored_document(table, doc_id, DocumentDeletion::Prepared { index_text })
        })
    }

    fn remove_stored_document(
        &self,
        table: &str,
        doc_id: DocId,
        deletion: DocumentDeletion,
    ) -> Result<(), SQLError> {
        let (table_name, t) = self
            .try_table_with_name(table)
            .map_err(|error| SQLError::Internal(format!("resolve table `{table}`: {error}")))?
            .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
        if let Some(read) = self.serializable_table_state_read(&t)? {
            read.observe_row(doc_id)?;
        }
        let (existed, source) = self.document_mutation_source(
            &table_name,
            &t,
            doc_id,
            matches!(deletion, DocumentDeletion::Prepared { .. }),
        )?;
        if existed {
            uqa_execution::serializable::observe_row_write(self, &table_name, doc_id)?;
        }
        let retirement = source
            .map(|source| {
                self.retire_document_version(
                    &table_name,
                    &t,
                    doc_id,
                    source,
                    TupleRetirement::Delete,
                    None,
                )
            })
            .transpose()?;
        let old_indexed = self.value_indexes_old_values(&t, doc_id)?;
        self.observe_value_index_write(
            &table_name,
            &t,
            doc_id,
            existed,
            old_indexed.as_ref(),
            None,
        )?;
        for (field, index) in t.vector_indexes.read().iter() {
            uqa_execution::serializable::vector::observe_write(
                self,
                &table_name,
                &t.columns.snapshot(),
                field,
                index,
                doc_id,
                uqa_execution::serializable::vector::VectorChange::Delete,
            )?;
        }
        let ordered = old_indexed
            .is_some()
            .then(|| self.prepare_value_index_change(&table_name, &t, doc_id, None))
            .transpose()?;
        let mut store = t.document_store.write();
        self.with_heap_retirement(&t, retirement, || {
            store
                .delete(doc_id)
                .map_err(|err| document_store_write_error(&err))
        })?;
        if retirement.is_some() {
            self.session
                .record_heap_change(&self.statistics.cumulative, &t, HeapChange::Delete);
        }
        self.persist_value_indexes_apply_write(&table_name, doc_id, None, None)?;
        self.publish_value_index_change(&t, ordered)?;
        drop(store);
        if !matches!(deletion, DocumentDeletion::Prepared { index_text: false }) {
            uqa_execution::serializable::text::remove_document(
                self,
                &table_name,
                t.columns.snapshot(),
                t.inverted_index.write().as_mut(),
                doc_id,
            )?;
        }
        for idx in t
            .vector_indexes
            .write()
            .live_mut()
            .map_err(|error| {
                uqa_execution::storage_errors::storage_error("write vector registrations", &error)
            })?
            .values_mut()
        {
            idx.delete(doc_id)
                .map_err(|error| SQLError::Internal(format!("delete indexed vector: {error}")))?;
        }
        let documents = if existed {
            super::DocumentCountChange::Removed
        } else {
            super::DocumentCountChange::Unchanged
        };
        self.mark_row_write(&table_name, &t, documents)
            .map_err(|err| SQLError::Internal(format!("invalidate column stats: {err}")))?;
        if existed {
            self.note_row_deleted(&table_name, doc_id)?;
        }
        // A caller can have staged this row without publishing it yet.
        self.publish_command_document(&table_name, doc_id, None)?;
        Ok(())
    }
}

#[cfg(test)]
mod tests;
