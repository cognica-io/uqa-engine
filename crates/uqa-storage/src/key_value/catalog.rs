//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Catalog facade implementation for key/value-backed persistence.

use std::sync::Arc;

use parking_lot::Mutex;
use serde::{Deserialize, Serialize};

use crate::catalog::{
    CatalogFacade, CatalogIndexRow, ColumnStatsInput, ColumnStatsRow, EdgeRow, ForeignServerRow,
    ForeignTableRow, GraphSnapshot, RelationIdentity, RelationKind, SchemaRow, SequenceOptions,
    SequenceReservationResult, SequenceRow, SequenceSetValueResult, TableSchema, ViewRow,
};
use crate::{StorageBackendError, StorageBackendResult};

use super::codec::{
    decode_stored_document_value, decode_string, decode_value, doc_length_key,
    doc_length_key_prefix, document_key_prefix, encode_stored_document_value, encode_value,
    field_stats_key, field_stats_key_prefix, key_with_tag, posting_cluster_positions_field_prefix,
    posting_cluster_positions_key_prefix, posting_cluster_score_field_prefix,
    posting_cluster_score_key_prefix, posting_document_key, posting_document_key_prefix,
    posting_field_prefix, posting_key_prefix, push_str, push_u64, read_str, read_u64,
    reverse_posting_key, reverse_posting_key_prefix, single_str_key, string_value,
    vector_field_prefix, vector_key_prefix,
};
use super::{
    KeyValueBatch, KeyValueStore, TAG_ANALYZER, TAG_ANALYZER_DESCRIPTOR, TAG_CATALOG_INDEX,
    TAG_COLUMN_STATS, TAG_EDGE, TAG_FIELD_ANALYZER_BINDING, TAG_FOREIGN_SERVER, TAG_FOREIGN_TABLE,
    TAG_GRAPH_MEMBERSHIP, TAG_METADATA, TAG_MODEL, TAG_NAMED_GRAPH, TAG_PATH_INDEX, TAG_RELATION,
    TAG_SCHEMA, TAG_SCORING_PARAMS, TAG_SEQUENCE, TAG_SEQUENCE_VALUE, TAG_TABLE,
    TAG_TABLE_FIELD_ANALYZER, TAG_VERTEX, TAG_VIEW,
};

mod analyzer_input;
mod analyzers;
pub(super) mod diskann;
mod foreign;
mod foreign_input;
mod graph_access;
mod graph_guards;
mod graph_observations;
mod graph_view;
mod graphs;
mod indexes;
mod input;
pub(super) mod keys;
mod migration;
mod models;
mod occurrence_lifecycle;
mod path_index_data;
mod physical_indexes;
mod record_revisions;
mod records;
mod relation_acl;
mod relations;
mod schema_table;
mod sequence_input;
mod sequences;
mod statistics_input;
mod table_data;
mod table_input;
mod tables;
mod text_input;
pub(super) use text_input::select_metadata;
mod views;

use keys::{
    batch_put_or_keep_existing, batch_rekey_prefix, batch_rekey_prefix_or_keep_existing,
    catalog_index_references_column, catalog_index_rename_column, column_stats_key,
    column_stats_prefix, decode_catalog_relation_key, decode_relation_key, edge_key,
    ensure_prefix_absent, graph_membership_graph_prefix, graph_membership_key,
    graph_membership_prefix, load_single_string_rows, register_migration_relation, relation_key,
    table_field_analyzer_field_prefix, table_field_analyzer_key, table_field_analyzer_prefix,
    vertex_key,
};
use migration::{
    apply_relation_migrations, collect_relation_migrations, validate_relation_parents,
};
use records::{
    StoredCatalogIndex, StoredColumnStats, StoredEdge, StoredForeignServer, StoredForeignTable,
    StoredRelation, StoredSequence, StoredSequenceValue, StoredVertex, StoredView,
    STORED_FOREIGN_TABLE_SECURITY_VERSION,
};

#[derive(Clone)]
pub struct KeyValueCatalog {
    store: Arc<dyn KeyValueStore>,
    graph_indexes_lock: Arc<Mutex<()>>,
}

impl KeyValueCatalog {
    pub fn new(store: Arc<dyn KeyValueStore>) -> Self {
        Self {
            store,
            graph_indexes_lock: Arc::new(Mutex::new(())),
        }
    }

    pub fn store(&self) -> Arc<dyn KeyValueStore> {
        Arc::clone(&self.store)
    }
}

impl CatalogFacade for KeyValueCatalog {
    fn begin_analyzer_input(
        &self,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::analyzer_input::CatalogAnalyzerInput> {
        self.analyzer_input(limits, control)
    }

    fn begin_foreign_table_load(
        &self,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::foreign_load::CatalogForeignTableLoad> {
        self.foreign_table_load(limits, control)
    }

    fn begin_index_input(
        &self,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::input::CatalogInput<crate::CatalogIndexRow>> {
        self.index_input(limits, control)
    }

    fn begin_index_load(
        &self,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::index_load::CatalogIndexLoad> {
        crate::catalog::index_load::CatalogIndexLoad::new(
            self.index_input(limits, control)?,
            crate::catalog::index_load::CatalogIndexOrder::Relation,
            control,
        )
    }

    fn begin_text_load(
        &self,
        family: crate::catalog::text_input::CatalogTextFamily,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> crate::StorageBackendResult<crate::catalog::text_load::CatalogTextLoad> {
        crate::catalog::text_load::CatalogTextLoad::new(
            self.text_input(family, limits, control)?,
            crate::catalog::text_load::CatalogTextOrder::Name,
            control,
        )
    }

    fn begin_text_input(
        &self,
        family: crate::catalog::text_input::CatalogTextFamily,
        limits: crate::catalog::text_input::CatalogTextLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::text_input::CatalogTextInput> {
        self.text_input(family, limits, control)
    }

    fn begin_metadata_input(
        &self,
        prefix: &str,
        limits: crate::catalog::text_input::CatalogTextLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::text_input::CatalogTextInput> {
        self.metadata_input(prefix, limits, control)
    }

    fn table_data_commit(
        &self,
        object: [u8; 16],
        generation: [u8; 16],
    ) -> StorageBackendResult<Option<(crate::mvcc::DatabaseId, crate::mvcc::CommitSequence)>> {
        // Every document mutation touches the owner marker, including deletes. Its
        // immutable payload is insufficient to distinguish successive commits.
        let marker = super::table_owners::Owner {
            object,
            generation,
            catalog: true,
        }
        .marker();
        let mut result = None;
        self.store.with_read_view(&mut |read| {
            result = read.committed_record_revision(&marker)?;
            Ok(())
        })?;
        Ok(result)
    }

    fn record_revisions(
        &self,
        records: &[crate::catalog::CatalogRecordRef<'_>],
    ) -> StorageBackendResult<Option<Vec<Option<crate::catalog::CatalogRecordRevision>>>> {
        if !self.store.transaction_model().is_versioned() {
            return Ok(None);
        }
        self.record_revisions_with_control(
            records,
            &uqa_core::memory::ProductionControl::uncontrolled(),
        )?
        .map(|revisions| {
            revisions
                .into_uncontrolled()
                .map_err(|_| StorageBackendError::Other("ordinary catalog revision owner".into()))
        })
        .transpose()
    }

    fn record_revisions_with_control(
        &self,
        records: &[crate::catalog::CatalogRecordRef<'_>],
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> StorageBackendResult<
        Option<uqa_core::memory::Produced<Vec<Option<crate::catalog::CatalogRecordRevision>>>>,
    > {
        control.check()?;
        if !self.store.transaction_model().is_versioned() {
            return Ok(None);
        }
        self.record_revisions_impl(records, control).map(Some)
    }

    fn transaction_model(&self) -> crate::StorageTransactionModel {
        self.store.transaction_model()
    }

    fn transaction_affinity(&self) -> Option<crate::StorageSessionAffinity> {
        self.store.transaction_affinity()
    }

    fn path_index_graph(&self, index: &str) -> StorageBackendResult<Option<String>> {
        self.with_graph_read(|read| Self::path_index_graph_from(read.read, index))
    }

    fn path_index_graph_with_control(
        &self,
        index: &str,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_core::memory::Budgeted<String>>> {
        self.text_point_with_control(
            &[super::TAG_PATH_INDEX_DATA, path_index_data::OWNER_STATE],
            crate::key_value::RecordReadVersion::Visible,
            index,
            limits,
            control,
        )
    }

    fn drop_graph_path_indexes(&self, graph: &str) -> StorageBackendResult<()> {
        self.with_graph_mutation(|read, batch| read.remove_paths(batch, graph))
    }

    fn clear_path_index_data(&self, index: &str) -> StorageBackendResult<()> {
        self.clear_path_index_data_impl(index)
    }

    fn save_path_index_pairs(
        &self,
        index: &str,
        sequence: &str,
        pairs: &[(u64, u64)],
    ) -> StorageBackendResult<()> {
        self.save_path_index_pairs_impl(index, sequence, pairs)
    }

    fn finish_path_index_data(
        &self,
        index: &str,
        graph: &str,
        definition: &str,
    ) -> StorageBackendResult<()> {
        self.finish_path_index_data_impl(index, graph, definition)
    }

    fn path_index_data_is_current(
        &self,
        index: &str,
        definition: &str,
    ) -> StorageBackendResult<bool> {
        self.path_index_data_is_current_impl(index, definition)
    }

    fn path_index_pairs(
        &self,
        index: &str,
        sequence: &str,
        after: Option<(u64, u64)>,
        limit: usize,
    ) -> StorageBackendResult<Vec<(u64, u64)>> {
        self.path_index_pairs_impl(index, sequence, after, limit)
    }

    fn graph_vertex(&self, id: u64) -> StorageBackendResult<Option<crate::GraphVertexRow>> {
        self.graph_vertex_impl(id)
    }

    fn graph_edge(&self, id: u64) -> StorageBackendResult<Option<EdgeRow>> {
        self.graph_edge_impl(id)
    }

    fn graph_entity_ids(
        &self,
        filter: crate::GraphEntityFilter<'_>,
        after: Option<u64>,
        limit: usize,
    ) -> StorageBackendResult<Vec<u64>> {
        self.graph_entity_ids_impl(filter, after, limit)
    }

    fn graph_entity_count(
        &self,
        filter: crate::GraphEntityFilter<'_>,
    ) -> StorageBackendResult<u64> {
        self.with_graph_read(|read| {
            let mut after = None;
            let mut count = 0_u64;
            loop {
                let ids = read.ids(filter, after, 256)?;
                if ids.is_empty() {
                    return Ok(count);
                }
                after = ids.last().copied();
                count = count
                    .checked_add(
                        u64::try_from(ids.len())
                            .map_err(|error| StorageBackendError::Other(error.to_string()))?,
                    )
                    .ok_or_else(|| {
                        StorageBackendError::Other("graph entity count overflow".into())
                    })?;
            }
        })
    }

    fn graph_entity_max_id(
        &self,
        kind: crate::GraphEntityKind,
    ) -> StorageBackendResult<Option<u64>> {
        self.with_graph_read(|read| {
            let filter = crate::GraphEntityFilter::new(kind, None);
            let mut after = None;
            loop {
                let ids = read.ids(filter, after, 256)?;
                if ids.is_empty() {
                    return Ok(after);
                }
                after = ids.last().copied();
            }
        })
    }

    fn graph_entity_memberships(
        &self,
        kind: crate::GraphEntityKind,
        id: u64,
    ) -> StorageBackendResult<Vec<String>> {
        self.graph_entity_memberships_impl(kind, id)
    }

    fn graph_has_membership(
        &self,
        kind: crate::GraphEntityKind,
        id: u64,
        graph: &str,
    ) -> StorageBackendResult<bool> {
        self.store
            .contains_key(&graph_membership_key(kind.as_str(), id, graph)?)
    }

    fn set_metadata(&self, key: &str, value: &str) -> StorageBackendResult<()> {
        self.set_metadata_impl(key, value)
    }

    fn delete_metadata(&self, key: &str) -> StorageBackendResult<()> {
        self.delete_metadata_impl(key)
    }

    fn heap_retirement_locations<'a>(
        &'a self,
        keys: &'a crate::mvcc::HeapRetirementKeys,
        control: &'a crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::mvcc::HeapRetirementLocations<'a>> {
        let prefix = super::codec::single_str_key_prefix(
            TAG_METADATA,
            keys.prefix(),
            keys.key_bytes(),
            control.memory(),
        )?;
        let read =
            super::index_view::read_view(self.store.as_ref(), |read| read.retain(&[&prefix]))?;
        let limits = crate::catalog::input::CatalogInputLimits {
            maximum_key_bytes: control.memory().limit(),
            maximum_value_bytes: control.memory().limit(),
        };
        Ok(
            keys.locations(crate::catalog::text_input::CatalogTextInput::new(
                read,
                &prefix,
                text_input::decode_metadata,
                limits,
                control,
            )?),
        )
    }

    fn delete_heap_retirements(
        &self,
        keys: &crate::mvcc::HeapRetirementKeys,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<()> {
        control.check()?;
        self.store.with_mutation(&mut |read, batch| {
            let prefix = super::codec::single_str_key_prefix(
                TAG_METADATA,
                keys.prefix(),
                keys.key_bytes(),
                read.control().memory(),
            )?;
            batch.delete_prefix_allow_absent(&prefix)
        })
    }

    fn get_metadata(&self, key: &str) -> StorageBackendResult<Option<String>> {
        self.get_metadata_impl(key)
    }

    fn get_metadata_with_control(
        &self,
        key: &str,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_core::memory::Budgeted<String>>> {
        self.text_point_with_control(
            &[TAG_METADATA],
            crate::key_value::RecordReadVersion::Visible,
            key,
            limits,
            control,
        )
    }

    fn following_metadata_with_control(
        &self,
        key: &str,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<Option<uqa_core::memory::Budgeted<String>>> {
        self.text_point_with_control(
            &[TAG_METADATA],
            crate::key_value::RecordReadVersion::FirstSuccessor,
            key,
            limits,
            control,
        )
    }

    fn metadata_has_private_changes(&self, key: &str) -> StorageBackendResult<bool> {
        self.metadata_has_private_changes_impl(key)
    }
    fn visit_metadata_with_prefix(
        &self,
        prefix: &str,
        visit: &mut crate::catalog::MetadataReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        self.visit_metadata_with_prefix_impl(prefix, None, visit)
    }

    fn visit_metadata_with_key_length(
        &self,
        prefix: &str,
        key_bytes: usize,
        visit: &mut crate::catalog::MetadataReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        self.visit_metadata_with_prefix_impl(prefix, Some(key_bytes), visit)
    }

    fn visit_metadata_page(
        &self,
        prefix: &str,
        key_bytes: usize,
        after: Option<&str>,
        limit: usize,
        visit: &mut crate::catalog::MetadataReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        super::index_view::read_view(self.store.as_ref(), |read| {
            read.control().check()?;
            if limit == 0 || key_bytes < prefix.len() {
                return Ok(());
            }
            let seek = super::codec::single_str_key_prefix(
                TAG_METADATA,
                prefix,
                key_bytes,
                read.control().memory(),
            )?;
            // The length segment belongs to the selected key space. Encoding the
            // cursor's own length here would compare widths before text.
            let start = after
                .filter(|name| *name >= prefix)
                .map(|name| {
                    super::codec::single_str_key_prefix(
                        TAG_METADATA,
                        name,
                        key_bytes,
                        read.control().memory(),
                    )
                })
                .transpose()?;
            read.visit_prefix_after(
                &seek,
                start.as_deref(),
                limit,
                read.control(),
                &mut |key, value| {
                    read.control().check()?;
                    visit(
                        schema_table::metadata_key(key)?,
                        schema_table::metadata_value(value)?,
                    )
                },
            )?;
            read.control().check()
        })
    }

    fn save_statistics_maintenance(
        &self,
        table: &str,
        state: &crate::statistics_maintenance::StatisticsMaintenance,
    ) -> StorageBackendResult<()> {
        let key = single_str_key(
            TAG_METADATA,
            &crate::statistics_maintenance::StatisticsMaintenance::key(table),
        )?;
        self.store.with_mutation(&mut |read, batch| {
            let value = state
                .encode(read.control())
                .map_err(crate::mvcc::VersionError::into_storage_error)?;
            batch.replace_statistics_maintenance(&key, &value)
        })
    }

    fn migrate_relation_namespace(&self) -> StorageBackendResult<()> {
        self.migrate_relation_namespace_impl()?;
        self.ensure_graph_lookup_indexes()
    }

    fn save_schema_row(&self, schema: &SchemaRow) -> StorageBackendResult<()> {
        self.save_schema_row_impl(schema)
    }

    fn schema_has_private_changes(&self, name: &str) -> StorageBackendResult<bool> {
        self.named_record_has_private_changes(TAG_SCHEMA, name)
    }

    fn drop_schema(&self, name: &str) -> StorageBackendResult<()> {
        self.drop_schema_impl(name)
    }

    fn load_schema_rows(&self) -> StorageBackendResult<Vec<SchemaRow>> {
        self.load_schema_rows_impl()
    }

    fn begin_sequence_load(
        &self,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::sequence_load::CatalogSequenceLoad> {
        self.sequence_load(limits, control)
    }

    fn begin_schema_load(
        &self,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::schema::load::CatalogSchemaLoad> {
        self.schema_load(limits, control)
    }

    fn save_table(&self, schema: &TableSchema) -> StorageBackendResult<()> {
        self.save_table_impl(schema)
    }

    fn begin_table_load(
        &self,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::table_load::CatalogTableLoad> {
        self.table_load(limits, control)
    }

    fn begin_table_input(
        &self,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::table_input::CatalogTableInput> {
        self.table_input(limits, control)
    }

    fn load_tables(&self) -> StorageBackendResult<Vec<TableSchema>> {
        self.load_tables_impl()
    }

    fn drop_table(&self, name: &str) -> StorageBackendResult<()> {
        self.drop_table_impl(name)
    }

    fn drop_table_and_data(&self, name: &str) -> StorageBackendResult<()> {
        self.drop_table_and_data_impl(name)
    }

    fn purge_table_data(&self, name: &str) -> StorageBackendResult<()> {
        self.purge_table_data_impl(name)
    }

    fn rename_table_data(&self, from: &str, to: &str) -> StorageBackendResult<()> {
        self.rename_table_data_impl(from, to)
    }

    fn drop_column_data(&self, table_name: &str, column_name: &str) -> StorageBackendResult<()> {
        self.drop_column_data_impl(table_name, column_name)
    }

    fn rename_column_data(
        &self,
        table_name: &str,
        from: &str,
        to: &str,
    ) -> StorageBackendResult<()> {
        self.rename_column_data_impl(table_name, from, to)
    }

    fn save_model(&self, name: &str, json: &str) -> StorageBackendResult<()> {
        self.save_model_impl(name, json)
    }

    fn load_models(&self) -> StorageBackendResult<Vec<(String, String)>> {
        self.load_models_impl()
    }

    fn load_model(&self, name: &str) -> StorageBackendResult<Option<String>> {
        self.load_model_impl(name)
    }

    fn drop_model(&self, name: &str) -> StorageBackendResult<()> {
        self.drop_model_impl(name)
    }

    fn save_scoring_params(&self, name: &str, params_json: &str) -> StorageBackendResult<()> {
        self.save_scoring_params_impl(name, params_json)
    }

    fn load_scoring_params(&self, name: &str) -> StorageBackendResult<Option<String>> {
        self.load_scoring_params_impl(name)
    }

    fn load_all_scoring_params(&self) -> StorageBackendResult<Vec<(String, String)>> {
        self.load_all_scoring_params_impl()
    }

    fn drop_scoring_params(&self, name: &str) -> StorageBackendResult<()> {
        self.drop_scoring_params_impl(name)
    }

    fn create_sequence_row(&self, sequence: &SequenceRow) -> StorageBackendResult<bool> {
        self.create_sequence_row_impl(sequence)
    }

    fn replace_sequence_row(&self, sequence: &SequenceRow) -> StorageBackendResult<bool> {
        self.replace_sequence_row_impl(sequence)
    }

    fn rename_sequence_row(&self, from: &str, to: &str) -> StorageBackendResult<bool> {
        self.rename_sequence_row_impl(from, to)
    }

    fn drop_sequence_row(&self, name: &str) -> StorageBackendResult<bool> {
        self.drop_sequence_row_impl(name)
    }

    fn load_sequence_rows(&self) -> StorageBackendResult<Vec<SequenceRow>> {
        self.load_sequence_rows_impl()
    }

    fn sequence_has_private_changes(
        &self,
        relation: &RelationIdentity,
        _object_id: [u8; 16],
    ) -> StorageBackendResult<bool> {
        self.sequence_has_private_changes_impl(relation)
    }

    fn sequence_value_has_private_changes(
        &self,
        object_id: [u8; 16],
        definition_generation: [u8; 16],
    ) -> StorageBackendResult<bool> {
        self.sequence_value_has_private_changes_impl(object_id, definition_generation)
    }

    fn migrate_sequence_values(&self) -> StorageBackendResult<()> {
        self.migrate_sequence_values_impl()
    }

    fn reserve_sequence_values(
        &self,
        name: &str,
        object_id: [u8; 16],
        definition_generation: [u8; 16],
    ) -> StorageBackendResult<SequenceReservationResult> {
        self.reserve_sequence_values_impl(name, object_id, definition_generation)
    }

    fn set_sequence_value(
        &self,
        name: &str,
        object_id: [u8; 16],
        definition_generation: [u8; 16],
        value: i64,
        called: bool,
        log_count: i64,
    ) -> StorageBackendResult<SequenceSetValueResult> {
        self.set_sequence_value_impl(
            name,
            object_id,
            definition_generation,
            value,
            called,
            log_count,
        )
    }

    fn log_sequence_values(
        &self,
        name: &str,
        object_id: [u8; 16],
        definition_generation: [u8; 16],
        expected: (i64, bool),
        logged: crate::catalog::SequenceValuePosition,
    ) -> StorageBackendResult<crate::catalog::SequenceLogResult> {
        self.log_sequence_values_impl(name, object_id, definition_generation, expected, logged)
    }

    fn save_view(&self, view: &ViewRow) -> StorageBackendResult<()> {
        self.save_view_impl(view)
    }

    fn rename_view(
        &self,
        from: &RelationIdentity,
        to: &RelationIdentity,
    ) -> StorageBackendResult<bool> {
        self.rename_view_impl(from, to)
    }

    fn drop_view(&self, relation: &RelationIdentity) -> StorageBackendResult<bool> {
        self.drop_view_impl(relation)
    }

    fn load_views(&self) -> StorageBackendResult<Vec<ViewRow>> {
        self.load_views_impl()
    }

    fn view_has_private_changes(&self, relation: &RelationIdentity) -> StorageBackendResult<bool> {
        self.view_has_private_changes_impl(relation)
    }

    fn save_named_graph(&self, name: &str) -> StorageBackendResult<()> {
        self.save_named_graph_impl(name)
    }
    fn guard_graph_definition(&self, graph: Option<&str>) -> StorageBackendResult<()> {
        self.guard_graph_definition_impl(graph)
    }
    fn load_named_graph_snapshot(&self, name: &str) -> StorageBackendResult<Option<GraphSnapshot>> {
        let (mut result, namespace) =
            self.with_graph_read(|read| Ok((read.snapshot(name)?, read.identifier_namespace()?)))?;
        if let (Some(snapshot), Some(allocator)) =
            (result.as_mut(), self.store.identifier_allocator())
        {
            snapshot.label_registry_json = crate::catalog::graph_identifiers::export_registry(
                &snapshot.label_registry_json,
                name,
                namespace,
                |key| allocator.identifier_watermark(key),
            )?;
        }
        Ok(result)
    }

    fn drop_named_graph(&self, name: &str) -> StorageBackendResult<()> {
        self.drop_named_graph_impl(name)
    }

    fn begin_graph_name_input(
        &self,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::input::CatalogInput<String>> {
        self.graph_name_input(limits, control)
    }

    fn load_named_graphs(&self) -> StorageBackendResult<Vec<String>> {
        self.load_named_graphs_impl()
    }
    fn named_graph_exists(&self, name: &str) -> StorageBackendResult<bool> {
        self.store
            .contains_key(&single_str_key(TAG_NAMED_GRAPH, name)?)
    }

    fn named_graph_exists_with_control(
        &self,
        name: &str,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<bool> {
        self.graph_name_exists_with_control(name, limits, control)
    }

    fn save_vertex(
        &self,
        vertex_id: u64,
        label: &str,
        properties_json: &str,
    ) -> StorageBackendResult<()> {
        self.save_vertex_impl(vertex_id, label, properties_json)
    }

    fn delete_vertex(&self, vertex_id: u64) -> StorageBackendResult<()> {
        self.delete_vertex_impl(vertex_id)
    }

    fn load_vertices(&self) -> StorageBackendResult<Vec<(u64, String, String)>> {
        self.load_vertices_impl()
    }

    fn save_edge(
        &self,
        edge_id: u64,
        source_id: u64,
        target_id: u64,
        label: &str,
        properties_json: &str,
    ) -> StorageBackendResult<()> {
        self.save_edge_impl(edge_id, source_id, target_id, label, properties_json)
    }

    fn delete_edge(&self, edge_id: u64) -> StorageBackendResult<()> {
        self.delete_edge_impl(edge_id)
    }

    fn load_edges(&self) -> StorageBackendResult<Vec<EdgeRow>> {
        self.load_edges_impl()
    }

    fn save_graph_membership(
        &self,
        entity_type: &str,
        entity_id: u64,
        graph_name: &str,
    ) -> StorageBackendResult<()> {
        self.save_graph_membership_impl(entity_type, entity_id, graph_name)
    }

    fn delete_graph_membership(
        &self,
        entity_type: &str,
        entity_id: u64,
        graph_name: &str,
    ) -> StorageBackendResult<()> {
        self.delete_graph_membership_impl(entity_type, entity_id, graph_name)
    }

    fn delete_graph_membership_for_graph(&self, graph_name: &str) -> StorageBackendResult<()> {
        self.delete_graph_membership_for_graph_impl(graph_name)
    }

    fn load_graph_memberships(&self) -> StorageBackendResult<Vec<(String, u64, String)>> {
        self.load_graph_memberships_impl()
    }

    fn purge_orphan_graph_entities(&self) -> StorageBackendResult<()> {
        self.purge_orphan_graph_entities_impl()
    }

    fn replace_named_graph(
        &self,
        graph_name: &str,
        snapshot: &GraphSnapshot,
    ) -> StorageBackendResult<()> {
        self.replace_named_graph_impl(graph_name, snapshot)
    }

    fn drop_named_graph_data(&self, graph_name: &str) -> StorageBackendResult<()> {
        self.drop_named_graph_data_impl(graph_name)
    }

    fn save_analyzer(&self, name: &str, config_json: &str) -> StorageBackendResult<()> {
        self.save_analyzer_impl(name, config_json)
    }

    fn drop_analyzer(&self, name: &str) -> StorageBackendResult<()> {
        self.drop_analyzer_impl(name)
    }

    fn load_analyzers(&self) -> StorageBackendResult<Vec<(String, String)>> {
        self.load_analyzers_impl()
    }

    fn save_analyzer_revision(
        &self,
        name: &str,
        config_json: &str,
        descriptor_json: &str,
    ) -> StorageBackendResult<()> {
        self.save_analyzer_revision_impl(name, config_json, descriptor_json)
    }

    fn load_analyzer_descriptors(&self) -> StorageBackendResult<Vec<(String, String)>> {
        load_single_string_rows(self.store.as_ref(), TAG_ANALYZER_DESCRIPTOR)
    }

    fn replace_table_field_analyzer_binding(
        &self,
        table: &str,
        field: &str,
        phase: &str,
        name: &str,
        binding_json: &str,
    ) -> StorageBackendResult<()> {
        self.replace_table_field_analyzer_binding_impl(table, field, phase, name, binding_json)
    }

    fn load_table_field_analyzer_bindings(
        &self,
    ) -> StorageBackendResult<Vec<(String, String, String)>> {
        self.load_table_field_analyzer_bindings_impl()
    }

    fn save_table_field_analyzer(
        &self,
        table_name: &str,
        field: &str,
        phase: &str,
        analyzer_name: &str,
    ) -> StorageBackendResult<()> {
        self.save_table_field_analyzer_impl(table_name, field, phase, analyzer_name)
    }

    fn replace_table_field_analyzer(
        &self,
        table_name: &str,
        field: &str,
        phase: &str,
        analyzer_name: &str,
    ) -> StorageBackendResult<()> {
        self.replace_table_field_analyzer_impl(table_name, field, phase, analyzer_name)
    }

    fn drop_table_field_analyzer_field(
        &self,
        table_name: &str,
        field: &str,
    ) -> StorageBackendResult<()> {
        self.drop_table_field_analyzer_field_impl(table_name, field)
    }

    fn drop_table_field_analyzers(&self, table_name: &str) -> StorageBackendResult<()> {
        self.drop_table_field_analyzers_impl(table_name)
    }

    fn load_table_field_analyzers(
        &self,
    ) -> StorageBackendResult<Vec<(String, String, String, String)>> {
        self.load_table_field_analyzers_impl()
    }

    fn save_foreign_server(
        &self,
        name: &str,
        fdw_type: &str,
        options_json: &str,
    ) -> StorageBackendResult<()> {
        self.save_foreign_server_impl(name, fdw_type, options_json)
    }

    fn drop_foreign_server(&self, name: &str) -> StorageBackendResult<()> {
        self.drop_foreign_server_impl(name)
    }

    fn load_foreign_servers(&self) -> StorageBackendResult<Vec<(String, String, String)>> {
        self.load_foreign_servers_impl()
    }

    fn save_foreign_server_row(&self, row: &ForeignServerRow) -> StorageBackendResult<()> {
        self.save_foreign_server_row_impl(row)
    }

    fn load_foreign_server_rows(&self) -> StorageBackendResult<Vec<ForeignServerRow>> {
        self.load_foreign_server_rows_impl()
    }

    fn save_foreign_table(&self, row: &ForeignTableRow) -> StorageBackendResult<()> {
        self.save_foreign_table_impl(row)
    }

    fn foreign_table_has_private_changes(
        &self,
        relation: &RelationIdentity,
    ) -> StorageBackendResult<bool> {
        self.relation_record_has_private_changes(TAG_FOREIGN_TABLE, relation)
    }

    fn rename_foreign_table(
        &self,
        from: &RelationIdentity,
        to: &RelationIdentity,
    ) -> StorageBackendResult<bool> {
        self.rename_foreign_table_impl(from, to)
    }

    fn update_foreign_table_security(
        &self,
        relation: &RelationIdentity,
        security: &crate::RelationSecurityRow,
    ) -> StorageBackendResult<bool> {
        self.update_foreign_table_security_impl(relation, security)
    }

    fn drop_foreign_table(&self, relation: &RelationIdentity) -> StorageBackendResult<()> {
        self.drop_foreign_table_impl(relation)
    }

    fn load_foreign_tables(&self) -> StorageBackendResult<Vec<ForeignTableRow>> {
        self.load_foreign_tables_impl()
    }

    fn save_catalog_index_row(&self, index: &CatalogIndexRow) -> StorageBackendResult<()> {
        self.save_catalog_index_impl(index)
    }

    fn drop_catalog_index(&self, relation: &RelationIdentity) -> StorageBackendResult<()> {
        self.drop_catalog_index_impl(relation)
    }

    fn drop_catalog_indexes_for_table(&self, table_name: &str) -> StorageBackendResult<()> {
        self.drop_catalog_indexes_for_table_impl(table_name)
    }

    fn load_catalog_indexes(&self) -> StorageBackendResult<Vec<CatalogIndexRow>> {
        self.load_catalog_indexes_impl()
    }

    fn save_path_index(
        &self,
        graph_name: &str,
        label_sequences_json: &str,
    ) -> StorageBackendResult<()> {
        self.save_path_index_impl(graph_name, label_sequences_json)
    }

    fn drop_path_index(&self, graph_name: &str) -> StorageBackendResult<()> {
        self.drop_path_index_impl(graph_name)
    }

    fn load_path_indexes(&self) -> StorageBackendResult<Vec<(String, String)>> {
        self.load_path_indexes_impl()
    }

    fn save_column_stats(&self, stats: ColumnStatsInput<'_>) -> StorageBackendResult<()> {
        self.save_column_stats_impl(stats)
    }

    fn replace_column_stats(
        &self,
        table_name: &str,
        stats: &[ColumnStatsInput<'_>],
    ) -> StorageBackendResult<()> {
        self.replace_column_stats_impl(table_name, stats)
    }

    fn begin_column_stats_input(
        &self,
        table_name: &str,
        limits: crate::catalog::input::CatalogInputLimits,
        control: &crate::read_control::StorageReadControl,
    ) -> StorageBackendResult<crate::catalog::input::CatalogInput<ColumnStatsRow>> {
        self.column_stats_input(table_name, limits, control)
    }

    fn load_column_stats(&self, table_name: &str) -> StorageBackendResult<Vec<ColumnStatsRow>> {
        self.load_column_stats_impl(table_name)
    }

    fn delete_column_stats(&self, table_name: &str) -> StorageBackendResult<()> {
        self.delete_column_stats_impl(table_name)
    }
}

#[cfg(test)]
mod tests;
