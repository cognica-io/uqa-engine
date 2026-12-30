//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind physical scans to the selected table generation.

use crate::TableState;
use uqa_execution::query::table_read::TableRead;
impl TableRead for TableState {
    fn statistics_owner(
        &self,
        source: &uqa_execution::cumulative::access::ScanSource,
    ) -> Option<uqa_core::catalog_identity::CatalogObjectIdentity> {
        use uqa_execution::cumulative::access::{ScanIndex, ScanSource};
        match source {
            ScanSource::Heap | ScanSource::BitmapHeap(_) => {
                Some(uqa_core::catalog_identity::CatalogObjectIdentity {
                    oid: i64::from(self.relation_oids().relation),
                    object_id: self.object_id(),
                })
            }
            ScanSource::Index {
                key: ScanIndex::PrimaryKey,
                ..
            } => self
                .key_constraints
                .snapshot()
                .iter()
                .find(|key| key.kind == uqa_sql::ast::TableKeyConstraintKind::PrimaryKey)
                .and_then(|key| key.index_identity),
            ScanSource::Index {
                key: ScanIndex::Catalog(owner),
                ..
            } => Some(*owner),
            ScanSource::Direct => None,
        }
    }

    fn column_definitions(&self) -> Vec<uqa_sql::ast::ColumnDef> {
        self.columns.read().clone()
    }
    fn read_documents(
        &self,
    ) -> parking_lot::RwLockReadGuard<'_, uqa_storage::StorageHandle<dyn uqa_storage::DocumentStore>>
    {
        self.document_store.read()
    }

    fn visible_document_count(&self) -> Result<usize, SQLError> {
        usize::try_from(self.stored_document_count()?)
            .map_err(|_| SQLError::Internal("document count exceeds usize".into()))
    }

    fn observe_tuple_header(
        &self,
        metadata: uqa_storage::DocumentMetadata,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> Result<uqa_storage::DocumentMetadata, uqa_sql::SQLError> {
        let Some(location) = metadata.tuple_location() else {
            return Ok(metadata);
        };
        let mark = self
            .tuple_versions
            .read_mark(self.document_id_namespace(), location, control)
            .map_err(|error| {
                uqa_execution::storage_errors::storage_error("read physical tuple header", &error)
            })?;
        Ok(mark.map_or(metadata, |mark| metadata.with_tuple_mark(mark)))
    }

    fn maps_integer_keys(&self) -> bool {
        *self.maps_integer_keys.read()
            && uqa_sql::semantics::key_identity::primary_key_can_name_rows(
                &self.key_constraints.snapshot(),
            )
    }

    fn for_each_indexed_fields(
        &self,
        ids: &[uqa_core::DocId],
        fields: &[&str],
        control: &uqa_storage::read_control::StorageReadControl,
        visitor: &mut dyn FnMut(uqa_core::DocId, bool, &[&uqa_core::Value]) -> bool,
    ) -> Result<Option<usize>, uqa_sql::SQLError> {
        let indexes = self.value_indexes.read();
        let Some(columns) = fields
            .iter()
            .map(|field| indexes.get(&uqa_storage::ValueIndexKey::Column((*field).to_owned())))
            .collect::<Option<Vec<_>>>()
        else {
            return Ok(None);
        };
        // Every accelerator indexes every row, so without a field to project any of them tells whether a row exists.
        let fallback = indexes.values().next();
        let Some(presence) = columns.first().or(fallback.as_ref()) else {
            return Ok(None);
        };
        let borrowed: Vec<_> = columns.iter().map(|column| &**column).collect();
        uqa_execution::catalog::index::value::visit_stored_fields(
            &borrowed, presence, ids, control, visitor,
        )
        .map(Some)
    }
}

use crate::Engine;
use uqa_execution::query::{
    table_read::QueryTableAccess,
    table_sources::{
        retrieval::{DirectVectorRetrieval, RetrievalAccess},
        TableRetrievalContext, TableScanContext,
    },
};
use uqa_sql::{SQLError, SQLParam, ScalarExpr};
impl Engine {
    pub(crate) fn table_scan_context(&self) -> TableScanContext<'_> {
        TableScanContext {
            tables: self,
            runtime: self.query_runtime_view(),
        }
    }
    pub(crate) fn table_retrieval_context(&self) -> TableRetrievalContext<'_> {
        TableRetrievalContext {
            tables: self,
            retrieval: self,
        }
    }
}
impl QueryTableAccess for Engine {
    fn scan_statistics(
        &self,
        table: &dyn TableRead,
        source: uqa_execution::cumulative::access::ScanSource,
    ) -> Result<uqa_execution::cumulative::access::RelationScan, SQLError> {
        use uqa_execution::cumulative::access::RelationScan;
        if !self.session.track_counts() {
            return Ok(RelationScan::default());
        }
        let Some(owner) = table.statistics_owner(&source) else {
            return Ok(RelationScan::default());
        };
        self.session
            .cumulative
            .relation_scan(&self.statistics.cumulative, owner, source)
    }

    fn index_read_control(
        &self,
    ) -> Result<uqa_storage::read_control::StorageReadControl, SQLError> {
        self.query_retention_control()
    }

    fn serializable_read(
        &self,
        name: &str,
    ) -> Result<Option<uqa_execution::serializable::SerializableRelationRead>, SQLError> {
        self.serializable_table_read(name)
    }

    fn table(&self, name: &str) -> Result<std::sync::Arc<dyn TableRead>, SQLError> {
        self.require_query_table(name)
            .map(|table| table as std::sync::Arc<dyn TableRead>)
    }
    fn index_projection(
        &self,
        table: &str,
        definition: &uqa_execution::catalog::CatalogTableSnapshot,
        index: uqa_execution::query::table_read::ScanIndex<'_>,
        fields: &[String],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<uqa_execution::query::table_read::IndexProjection>, SQLError> {
        use uqa_execution::query::table_read::ScanIndex;
        let relation;
        let key = match index {
            ScanIndex::Catalog(name) => {
                let Some(selected) =
                    self.try_resolve_catalog_index_relation(name)
                        .map_err(|error| {
                            uqa_execution::storage_errors::storage_error(
                                "resolve selected index",
                                &error,
                            )
                        })?
                else {
                    return Ok(None);
                };
                relation = selected;
                ScanIndex::Catalog(&relation.name)
            }
            ScanIndex::Field(_) | ScanIndex::Owner(_) => index,
        };
        let declarations = self.physical_index_definitions().map_err(|error| {
            uqa_execution::storage_errors::storage_error("resolve index scan", &error)
        })?;
        declarations.scan_projection(table, definition, key, fields, control)
    }
    fn index_holds_fields(
        &self,
        name: &str,
        table: &std::sync::Arc<dyn TableRead>,
        fields: &[String],
    ) -> Result<bool, SQLError> {
        self.prepare_index_only_read(name, table, fields)
    }
    fn table_row_estimate(&self, name: &str) -> Result<u64, SQLError> {
        self.table_row_estimate(name)
    }
}
impl uqa_execution::query::indexed_filter::QueryIndexRead for Engine {
    fn field_value_catalog(&self) -> Option<&dyn uqa_sql::expr::SQLValueCatalog> {
        Some(self)
    }

    fn ordered_value_index(
        &self,
        table: &str,
        field: &str,
        predicate: &uqa_core::Predicate,
        descending: bool,
    ) -> Result<Option<uqa_execution::query::indexed_filter::OrderedIndexRead>, SQLError> {
        self.ordered_column_read(table, field, predicate, descending)
    }

    fn visit_equality_key(
        &self,
        table: &str,
        probe: &uqa_execution::catalog::index::physical::EqualityProbe,
        visit: &mut dyn FnMut(uqa_core::DocId) -> Result<(), SQLError>,
    ) -> Result<bool, SQLError> {
        use uqa_execution::catalog::index::physical::EqualityKey;
        let Some((key, physical)) = &probe.physical else {
            return Ok(false);
        };
        let bucket;
        let predicate = match physical {
            EqualityKey::Stored(predicate) => predicate,
            EqualityKey::HashProcedure(oid) => {
                let uqa_core::Predicate::Equals(value) = &probe.predicate else {
                    return Err(SQLError::Internal("invalid hash index bound".into()));
                };
                let code = uqa_sql::catalog::index::operator_classes::hash_with_procedure(
                    *oid,
                    value,
                    self,
                    &self.query_retention_control()?.production_control(),
                )?;
                bucket = uqa_core::Predicate::Equals(uqa_core::Value::Int(i64::from(code)));
                &bucket
            }
        };
        let state = self.require_query_table(table)?;
        if let Some(read) = self.serializable_table_read(table)? {
            // Serializable writes publish column ranges. The leading range covers absent tuples as well as hits.
            read.observe_column_index(
                &state.columns.snapshot(),
                &uqa_storage::ValueIndexKey::Column(probe.field.clone()),
                &probe.predicate,
            )?;
        }
        self.visit_value_index_key_state(table, &state, key, predicate, visit)
    }

    fn visit_value_index(
        &self,
        table: &str,
        field: &str,
        predicate: &uqa_core::Predicate,
        visit: &mut dyn FnMut(uqa_core::DocId) -> Result<(), SQLError>,
    ) -> Result<Option<uqa_execution::cumulative::access::ScanSource>, SQLError> {
        self.value_index_query_visit(table, field, predicate, visit)
    }

    fn visit_exact_command_matches(
        &self,
        table: &str,
        field: &str,
        value: &uqa_core::Value,
        visit: &mut dyn FnMut(uqa_core::DocId) -> Result<(), SQLError>,
    ) -> Result<uqa_execution::query::document_changes::DocumentChanges, SQLError> {
        let table = self.command_overlay_table_name(table)?;
        uqa_execution::mutation::overlay::CommandMutationOverlay::visit_column_matches_with_catalog(
            &mut self.session.command_mutation_overlays.lock(),
            &table,
            &[field.to_owned()],
            std::slice::from_ref(value),
            &self.query_retention_control()?,
            Some(self),
            visit,
        )
    }

    fn value_index_scan(
        &self,
        table: &str,
        field: &str,
        predicate: &uqa_core::Predicate,
    ) -> Result<Option<uqa_core::PostingList>, SQLError> {
        self.value_index_query_scan(table, field, predicate)
    }

    fn command_overlay_changes(
        &self,
        table: &str,
    ) -> Result<Option<uqa_execution::query::document_changes::DocumentChanges>, SQLError> {
        self.command_overlay_changes(table)
    }

    fn exact_command_matches(
        &self,
        table: &str,
        field: &str,
        value: &uqa_core::Value,
    ) -> Result<uqa_execution::mutation::overlay::CommandIndexProbe, SQLError> {
        let table = self.command_overlay_table_name(table)?;
        let control = self.query_retention_control()?;
        uqa_execution::mutation::overlay::CommandMutationOverlay::column_matches_with_catalog(
            &mut self.session.command_mutation_overlays.lock(),
            &table,
            &[field.to_owned()],
            std::slice::from_ref(value),
            &control,
            Some(self),
        )
    }
}
impl RetrievalAccess for Engine {
    fn direct_vector_retrieval(
        &self,
        predicate: &ScalarExpr,
        params: &[SQLParam],
    ) -> Result<Option<DirectVectorRetrieval>, SQLError> {
        self.retrieval_binding()
            .direct_vector_retrieval(predicate, params)
    }
    fn knn_entries(
        &self,
        table: &str,
        field: &str,
        query: &[f32],
        top_k: usize,
        committed: bool,
    ) -> Result<Vec<crate::ScoredEntry>, SQLError> {
        if committed {
            self.committed_knn_entries(table, field, query, top_k)
        } else {
            self.knn_search_leaf(
                table,
                field,
                query,
                top_k,
                self.runtime.diagnostics.capture().as_ref(),
            )
        }
    }
    fn retrieval_entries(
        &self,
        table: &str,
        predicate: &ScalarExpr,
        params: &[SQLParam],
        committed: bool,
    ) -> Result<Option<Vec<crate::ScoredEntry>>, SQLError> {
        if committed {
            self.committed_retrieval_entries(table, predicate, params)
        } else {
            crate::operator_tree_bridge::run_optimised(self, table, Some(predicate), params)
        }
    }
    fn retrieval_input(
        &self,
        table: &str,
        predicate: &ScalarExpr,
        params: &[SQLParam],
        committed: bool,
        output: uqa_execution::query::block::context::RetrievalOutput,
    ) -> Result<Option<uqa_execution::query::scored_input::ProducedScoredEntries>, SQLError> {
        let read = |session: &Engine, table: &str| {
            uqa_execution::query::block::where_filter::capture_typed_retrieval(
                &session.source_execution_context(),
                table,
                Some(predicate),
                params,
                &crate::capabilities::query_scope::new_for_current_routine(session)?,
                output,
            )
        };
        if committed {
            self.with_committed_retrieval(table, read)
        } else {
            read(self, table)
        }
    }
}

impl uqa_execution::query::block::context::QueryDocumentRead for Engine {
    fn document_ids(&self, table: &str) -> Result<Vec<uqa_core::DocId>, SQLError> {
        self.query_table_doc_ids(table)
    }
    fn document(
        &self,
        table: &str,
        doc_id: uqa_core::DocId,
    ) -> Result<Option<uqa_storage::document_store::Document>, SQLError> {
        self.get_query_document(table, doc_id)
    }
    fn document_fields(
        &self,
        table: &str,
        ids: &[uqa_core::DocId],
        fields: &[&str],
    ) -> Result<std::collections::BTreeMap<uqa_core::DocId, Vec<uqa_core::Value>>, SQLError> {
        self.get_query_document_fields_multi(table, ids, fields)
    }
    fn bind_document_fields<'a>(
        &'a self,
        table: &'a str,
        columns: &'a [String],
    ) -> Result<uqa_execution::query::block::context::DocumentFieldReader<'a>, SQLError> {
        self.bind_query_document_projection(table)?
            .bind_fields(columns)
    }
    fn column_definitions(
        &self,
        table: &str,
    ) -> Result<Option<Vec<uqa_sql::ast::ColumnDef>>, String> {
        self.try_describe_query_table(table)
            .map_err(|error| error.to_string())
    }
    fn command_overlay_holds(&self, table: &str) -> Result<bool, SQLError> {
        self.command_overlay_holds(table)
    }
}

use uqa_execution::{
    serializable::{SerializableRelationRead, SerializableWrites},
    storage_errors::storage_error,
};
use uqa_sql::ast::RelationPersistence;

impl Engine {
    pub(crate) fn serializable_table_read(
        &self,
        table: &str,
    ) -> Result<Option<SerializableRelationRead>, SQLError> {
        self.serializable_table_read_using(|| self.require_query_table(table))
    }

    pub(crate) fn serializable_table_state_read(
        &self,
        table: &std::sync::Arc<TableState>,
    ) -> Result<Option<SerializableRelationRead>, SQLError> {
        self.serializable_table_read_using(|| Ok(std::sync::Arc::clone(table)))
    }

    fn serializable_table_read_using(
        &self,
        table: impl FnOnce() -> Result<std::sync::Arc<TableState>, SQLError>,
    ) -> Result<Option<SerializableRelationRead>, SQLError> {
        let Some(session) = self.serializable_session() else {
            return Ok(None);
        };
        let Some(context) = session
            .serializable_read_context()
            .map_err(|error| storage_error("retain serializable reader", &error))?
        else {
            return Ok(None);
        };
        let table = table()?;
        Ok(
            (table.persistence != RelationPersistence::Temporary).then(|| {
                SerializableRelationRead::new(
                    table.object_id(),
                    context,
                    &self.runtime.cancellation,
                )
            }),
        )
    }
}
