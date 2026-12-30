//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind physical publication to the active storage and transaction generation.
use crate::Engine;
use std::collections::BTreeMap;
use uqa_core::{DocId, FieldName};
use uqa_execution::cumulative::relations::HeapChange;
use uqa_execution::mutation::{
    identity::MutationIdentifiers,
    publication::{
        DocumentVectors, MutationConstraintDeferrals, MutationHistory, MutationStorage,
        MutationTextIndex, PublicationContext,
    },
};
use uqa_sql::SQLError;
use uqa_storage::document_store::Document;
impl Engine {
    pub(crate) fn mutation_publication_context(&self) -> PublicationContext<'_> {
        PublicationContext {
            observations: self,
            storage: self,
            text: self,
            history: self,
            deferrals: self,
            identifiers: self,
            catalog: self,
        }
    }
}
impl MutationIdentifiers for Engine {
    fn allocate_next_id(&self, table: &str) -> Result<DocId, SQLError> {
        Engine::allocate_next_id(self, table)
    }
    fn allocate_unmapped_id(&self, table: &str) -> Result<DocId, SQLError> {
        Engine::allocate_unmapped_id(self, table)
    }
    fn maps_integer_keys(&self, table: &str) -> Result<bool, SQLError> {
        use uqa_execution::query::table_read::TableRead;
        Ok(self.require_table(table)?.maps_integer_keys())
    }
    fn advance_next_id(&self, table: &str, doc_id: DocId) -> uqa_storage::StorageBackendResult<()> {
        Engine::advance_next_id(self, table, doc_id)
    }
    fn persist_next_id(&self, table: &str) -> uqa_storage::StorageBackendResult<()> {
        Engine::persist_next_id(self, table)
    }
    fn generates_unused_identities(&self, table: &str) -> Result<bool, SQLError> {
        // A member of a partition hierarchy draws its identities from the hierarchy's owner, whose watermark is not this table's.
        if uqa_sql::semantics::partition::partition_hierarchy_root(self, table)?.is_some() {
            return Ok(false);
        }
        let state = self
            .try_table(table)
            .map_err(|error| SQLError::Internal(error.to_string()))?
            .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
        self.table_identifier_allocator(&state)
            .map(|allocator| allocator.is_durable())
            .map_err(|error| {
                uqa_execution::storage_errors::storage_error("inspect document identities", &error)
            })
    }
}
impl MutationStorage for Engine {
    fn can_defer_document_text(&self, table: &str) -> Result<bool, SQLError> {
        let table = self
            .try_resolve_table_name(table)
            .map_err(|error| SQLError::Internal(error.to_string()))?
            .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
        Ok(!self
            .physical_index_definitions()
            .map_err(|error| SQLError::Internal(error.to_string()))?
            .row_publication_uses_expressions(&table))
    }

    fn delete_document(&self, table: &str, doc_id: DocId) -> Result<(), SQLError> {
        self.delete_prepared_document(table, doc_id, true)
    }
    fn observe_document_identity(
        &self,
        table: &str,
        doc_id: DocId,
    ) -> Result<uqa_storage::mvcc::ObservedIdentifier, SQLError> {
        let state = self
            .try_table(table)
            .map_err(|error| SQLError::Internal(error.to_string()))?
            .ok_or_else(|| SQLError::UnknownTable(table.into()))?;
        self.table_identifier_allocator(&state)
            .and_then(|allocator| allocator.observe_durably(doc_id))
            .map_err(|error| {
                uqa_execution::storage_errors::storage_error("observe document identity", &error)
            })
    }
    fn delete_document_deferred_text(&self, table: &str, doc_id: DocId) -> Result<(), SQLError> {
        self.delete_prepared_document(table, doc_id, false)
    }
    fn insert_document(
        &self,
        table: &str,
        doc_id: DocId,
        document: uqa_execution::mutation::prepared::IndexedDocument<'_>,
        vectors: DocumentVectors,
        inserted: uqa_execution::mutation::publication::InsertedIdentity,
    ) -> Result<(), SQLError> {
        self.add_prepared_document_with_vector_values(
            table, doc_id, document, vectors, inserted, true,
        )
    }
    fn insert_document_deferred_text(
        &self,
        table: &str,
        doc_id: DocId,
        document: uqa_execution::mutation::prepared::IndexedDocument<'_>,
        vectors: DocumentVectors,
        inserted: uqa_execution::mutation::publication::InsertedIdentity,
    ) -> Result<(), SQLError> {
        self.add_prepared_document_with_vector_values(
            table, doc_id, document, vectors, inserted, false,
        )
    }
    fn rewrite_document(
        &self,
        table: &str,
        doc_id: DocId,
        document: uqa_execution::mutation::prepared::IndexedDocument<'_>,
    ) -> Result<(), SQLError> {
        self.rewrite_prepared_document(table, doc_id, document, true)
    }
    fn rewrite_document_deferred_text(
        &self,
        table: &str,
        doc_id: DocId,
        document: uqa_execution::mutation::prepared::IndexedDocument<'_>,
    ) -> Result<(), SQLError> {
        self.rewrite_prepared_document(table, doc_id, document, false)
    }
}
impl MutationTextIndex for Engine {
    fn text_fields(
        &self,
        table: &str,
        document: &Document,
    ) -> Result<BTreeMap<FieldName, String>, SQLError> {
        self.prepared_document_text_fields(table, document)
    }
    fn add_documents(
        &self,
        table: &str,
        documents: Vec<(DocId, BTreeMap<FieldName, String>)>,
    ) -> Result<(), SQLError> {
        self.add_prepared_fts_documents(table, documents)
    }
}
impl MutationHistory for Engine {
    fn note_rewrite(
        &self,
        old_table: &str,
        old_doc_id: DocId,
        new_table: &str,
        new_doc_id: DocId,
    ) -> Result<(), SQLError> {
        self.note_row_rewritten_between_tables(old_table, old_doc_id, new_table, new_doc_id)
    }
}
impl MutationConstraintDeferrals for Engine {
    fn inserted(&self, table: &str, doc_id: DocId) -> Result<(), SQLError> {
        self.defer_inserted_foreign_key_checks(table, doc_id)
    }
    fn rewritten(
        &self,
        table: &str,
        doc_id: DocId,
        old: Option<&Document>,
        new: &Document,
    ) -> Result<(), SQLError> {
        self.defer_rewritten_foreign_key_checks(table, doc_id, old, new)
    }
}

impl uqa_execution::mutation::staging::MutationCommandRows for Engine {
    fn begin_retirements(&self) -> Option<uqa_storage::mvcc::TupleRetirementCommand> {
        self.storage
            .backend
            .as_ref()?
            .tuple_version_marks()?
            .begin_retirements()
    }

    fn retire_tuple(
        &self,
        table: &str,
        doc_id: DocId,
        operation: uqa_execution::mutation::staging::TupleRetirement<'_>,
        retirements: Option<&uqa_storage::mvcc::TupleRetirementCommand>,
    ) -> Result<uqa_storage::DocumentMetadata, SQLError> {
        self.with_prepared_row_write_transaction(table, |engine| {
            let metadata = engine
                .get_query_document_metadata(table, doc_id)?
                .ok_or_else(|| {
                    SQLError::Internal(format!(
                        "document `{table}` row {doc_id} has no tuple metadata"
                    ))
                })?;
            let state = engine.require_table(table)?;
            let deleted = matches!(
                operation,
                uqa_execution::mutation::staging::TupleRetirement::Delete
            );
            let retired = engine.retire_document_version(
                table,
                &state,
                doc_id,
                metadata,
                operation,
                retirements,
            )?;
            let header =
                engine.with_heap_retirement(&state, Some(retired), || Ok(retired.header))?;
            if deleted {
                engine.record_heap_mutation(table, &state, HeapChange::Delete, &[])?;
            }
            Ok(header)
        })
    }

    fn install_tuple(
        &self,
        table: &str,
        doc_id: DocId,
        fields: &Document,
        metadata: uqa_storage::DocumentMetadata,
        update: Option<uqa_execution::mutation::staging::UpdatePlacement>,
        command: Option<&uqa_storage::mvcc::TupleRetirementCommand>,
    ) -> Result<(), SQLError> {
        let state = self.require_table(table)?;
        let reads = self.query_retention_control()?;
        let widths = uqa_execution::maintenance::analyze::values::version_widths(
            &state.columns.snapshot(),
            fields,
            reads.production_control(),
        )?;
        self.storage
            .install_document(&state, doc_id, metadata, command, &reads, || Ok(()))?;
        let change = update.map_or(HeapChange::Insert, HeapChange::Update);
        self.record_heap_mutation(table, &state, change, &widths)
    }

    fn index_command_row(
        &self,
        table: &str,
        fields: std::sync::Arc<Document>,
        metadata: uqa_storage::DocumentMetadata,
    ) -> Result<uqa_execution::mutation::overlay::CommandStoredDocument, SQLError> {
        let table = self.command_overlay_table_name(table)?;
        self.command_indexed_document(
            &table,
            fields,
            metadata,
            None,
            &self.query_retention_control()?,
        )
    }

    fn update_command_overlay(
        &self,
        table: &str,
        doc_id: DocId,
        document: Option<uqa_execution::mutation::overlay::CommandStoredDocument>,
    ) -> Result<(), SQLError> {
        Engine::update_command_overlay(self, table, doc_id, document)
    }
}
impl Engine {
    pub(crate) fn mutation_staging_context(
        &self,
    ) -> uqa_execution::mutation::staging::MutationStagingContext<'_> {
        uqa_execution::mutation::staging::MutationStagingContext {
            commands: self,
            retirements: None,
            constraints: self.constraint_execution_context(),
            triggers: self.trigger_execution_context(),
        }
    }
}

use uqa_execution::serializable::SerializableWrites;
use uqa_sql::ast::RelationPersistence;
use uqa_storage::mvcc::SerializableSession;

impl SerializableWrites for Engine {
    fn serializable_session(&self) -> Option<&dyn SerializableSession> {
        self.storage.backend.as_ref()?.serializable_session()
    }

    fn serializable_cancellation(&self) -> &uqa_core::CancellationToken {
        &self.runtime.cancellation
    }

    fn serializable_write_object(&self, table: &str) -> Result<Option<[u8; 16]>, SQLError> {
        let table = self.require_table(table)?;
        Ok((table.persistence != RelationPersistence::Temporary).then_some(table.object_id()))
    }
}
