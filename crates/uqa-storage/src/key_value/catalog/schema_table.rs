//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Metadata, schema, table, column, and owned-data lifecycle.

use super::super::vector_index::origin::populations;
use super::analyzers::field_binding_key;
use super::occurrence_lifecycle::{drop_occurrence_field, rename_occurrence_field};
use super::physical_indexes::{
    drop_field_indexes, reject_diskann_field_merge, rename_field_indexes, rename_vector_data,
};
use super::{
    apply_relation_migrations, batch_put_or_keep_existing, batch_rekey_prefix_or_keep_existing,
    catalog_index_references_column, catalog_index_rename_column, collect_relation_migrations,
    column_stats_key, decode_relation_key, decode_stored_document_value, decode_string,
    decode_value, doc_length_key, doc_length_key_prefix, document_key_prefix,
    encode_stored_document_value, encode_value, field_stats_key, key_with_tag,
    posting_cluster_positions_field_prefix, posting_cluster_score_field_prefix,
    posting_document_key, posting_document_key_prefix, posting_field_prefix, read_str, read_u64,
    relation_key, reverse_posting_key, reverse_posting_key_prefix, single_str_key, string_value,
    table_field_analyzer_field_prefix, validate_relation_parents, vector_field_prefix,
    CatalogFacade, KeyValueBatch, KeyValueCatalog, RelationKind, StorageBackendError,
    StorageBackendResult, StoredCatalogIndex, TAG_CATALOG_INDEX, TAG_METADATA, TAG_RELATION,
    TAG_SCHEMA,
};

fn observe_graph_scope_clear(batch: &mut dyn KeyValueBatch) -> StorageBackendResult<()> {
    if batch.serializable_participant().is_some() {
        let namespace =
            crate::catalog::graph_identifiers::GraphIdentifierNamespace::new(None, [0; 16]);
        batch.observe_serializable_write(crate::catalog::graph_observations::scope_lifetime(
            namespace,
        ))?;
    }
    Ok(())
}

fn rename_document_scoped_fts_fields(
    catalog: &KeyValueCatalog,
    batch: &mut dyn KeyValueBatch,
    table_name: &str,
    from: &str,
    to: &str,
) -> StorageBackendResult<()> {
    for (key, value) in catalog
        .store
        .scan_prefix(&doc_length_key_prefix(table_name)?)?
    {
        let mut offset = 1;
        let _table = read_str(&key, &mut offset)?;
        let doc_id = read_u64(&key, &mut offset)?;
        let field = read_str(&key, &mut offset)?;
        if field.eq_ignore_ascii_case(from) {
            batch_put_or_keep_existing(
                catalog.store.as_ref(),
                batch,
                &doc_length_key(table_name, doc_id, to)?,
                &value,
            )?;
            batch.delete(&key)?;
        }
    }
    for (key, value) in catalog
        .store
        .scan_prefix(&reverse_posting_key_prefix(table_name)?)?
    {
        let mut offset = 1;
        let _table = read_str(&key, &mut offset)?;
        let doc_id = read_u64(&key, &mut offset)?;
        let field = read_str(&key, &mut offset)?;
        let term = read_str(&key, &mut offset)?;
        if field.eq_ignore_ascii_case(from) {
            batch_put_or_keep_existing(
                catalog.store.as_ref(),
                batch,
                &reverse_posting_key(table_name, doc_id, to, &term)?,
                &value,
            )?;
            batch.delete(&key)?;
        }
    }
    for (key, value) in catalog
        .store
        .scan_prefix(&posting_document_key_prefix(table_name)?)?
    {
        let mut offset = 1;
        let _table = read_str(&key, &mut offset)?;
        let doc_id = read_u64(&key, &mut offset)?;
        let field = read_str(&key, &mut offset)?;
        if field.eq_ignore_ascii_case(from) {
            batch_put_or_keep_existing(
                catalog.store.as_ref(),
                batch,
                &posting_document_key(table_name, doc_id, to)?,
                &value,
            )?;
            batch.delete(&key)?;
        }
    }
    Ok(())
}

pub(super) fn visit_metadata(
    read: &dyn crate::key_value::KeyValueRead,
    prefix: &str,
    key_bytes: Option<usize>,
    visit: &mut crate::catalog::MetadataReadVisitor<'_>,
) -> StorageBackendResult<()> {
    read.control().check()?;
    if key_bytes.is_some_and(|length| length < prefix.len()) {
        return Ok(());
    }
    let encoded = key_bytes
        .map(|length| {
            super::super::codec::single_str_key_prefix(
                TAG_METADATA,
                prefix,
                length,
                read.control().memory(),
            )
        })
        .transpose()?;
    let seek = encoded.as_deref().unwrap_or(&[TAG_METADATA]);
    read.visit_prefix(seek, &mut |key, value| {
        read.control().check()?;
        let name = metadata_key(key)?;
        if name.starts_with(prefix) && key_bytes.is_none_or(|length| name.len() == length) {
            visit(name, metadata_value(value)?)?;
        }
        read.control().check()
    })?;
    read.control().check()
}

pub(super) fn metadata_key(key: &[u8]) -> StorageBackendResult<&str> {
    let mut offset = 1;
    let name = std::str::from_utf8(super::super::codec::read_segment(key, &mut offset)?).map_err(
        |error| StorageBackendError::Other(format!("invalid UTF-8 metadata key: {error}")),
    )?;
    if offset != key.len() {
        return Err(StorageBackendError::Other(
            "metadata key has trailing bytes".into(),
        ));
    }
    Ok(name)
}

pub(super) fn metadata_value(value: &[u8]) -> StorageBackendResult<&str> {
    std::str::from_utf8(value).map_err(|error| {
        StorageBackendError::Other(format!("invalid UTF-8 metadata value: {error}"))
    })
}

impl KeyValueCatalog {
    pub(super) fn visit_metadata_with_prefix_impl(
        &self,
        prefix: &str,
        key_bytes: Option<usize>,
        visit: &mut crate::catalog::MetadataReadVisitor<'_>,
    ) -> StorageBackendResult<()> {
        crate::key_value::index_view::read_view(self.store.as_ref(), |read| {
            visit_metadata(read, prefix, key_bytes, visit)
        })
    }
    pub(super) fn set_metadata_impl(&self, key: &str, value: &str) -> StorageBackendResult<()> {
        let identifiers = self.store.identifier_allocator().is_some();
        if let Some(graph) = key.strip_prefix("graph_label_registry::") {
            return self.store.with_mutation(&mut |read, batch| {
                super::graph_view::GraphRead { read, identifiers }.observe_label_registry_change(
                    batch,
                    graph,
                    Some(value),
                )?;
                if identifiers {
                    let view = super::graph_view::GraphRead { read, identifiers };
                    view.fence_definition(batch, graph)?;
                    view.observe_registry(batch, graph, value)?;
                }
                Self::invalidate_graph_path_data(read, batch, graph)?;
                batch.put(&single_str_key(TAG_METADATA, key)?, &string_value(value))
            });
        }
        if key == "graph_identifier_generation" && identifiers {
            return self.store.with_mutation(&mut |_, batch| {
                observe_graph_scope_clear(batch)?;
                batch.fence_record(&single_str_key(
                    TAG_METADATA,
                    "graph_identifier_data_revision",
                )?)?;
                batch.put(&single_str_key(TAG_METADATA, key)?, &string_value(value))
            });
        }
        self.store
            .put(&single_str_key(TAG_METADATA, key)?, &string_value(value))
    }

    pub(super) fn delete_metadata_impl(&self, key: &str) -> StorageBackendResult<()> {
        let identifiers = self.store.identifier_allocator().is_some();
        self.store.with_mutation(&mut |read, batch| {
            if let Some(graph) = key.strip_prefix("graph_label_registry::") {
                super::graph_view::GraphRead { read, identifiers }
                    .observe_label_registry_change(batch, graph, None)?;
                if identifiers {
                    super::graph_view::GraphRead { read, identifiers }
                        .fence_definition(batch, graph)?;
                }
                Self::invalidate_graph_path_data(read, batch, graph)?;
            }
            if key == "graph_identifier_generation" && identifiers {
                observe_graph_scope_clear(batch)?;
                batch.fence_record(&single_str_key(
                    TAG_METADATA,
                    "graph_identifier_data_revision",
                )?)?;
            }
            batch.delete(&single_str_key(TAG_METADATA, key)?)
        })
    }

    pub(super) fn get_metadata_impl(&self, key: &str) -> StorageBackendResult<Option<String>> {
        self.store
            .get(&single_str_key(TAG_METADATA, key)?)?
            .map(decode_string)
            .transpose()
    }

    pub(super) fn metadata_has_private_changes_impl(
        &self,
        name: &str,
    ) -> StorageBackendResult<bool> {
        self.named_record_has_private_changes(TAG_METADATA, name)
    }

    pub(super) fn named_record_has_private_changes(
        &self,
        tag: u8,
        name: &str,
    ) -> StorageBackendResult<bool> {
        if !self.store.transaction_model().is_versioned() {
            return Ok(false);
        }
        let key = single_str_key(tag, name)?;
        crate::key_value::index_view::read_view(self.store.as_ref(), |read| {
            Ok(read.revision(&[&key])?.has_private_changes())
        })
    }

    pub(super) fn migrate_relation_namespace_impl(&self) -> StorageBackendResult<()> {
        let migrations = collect_relation_migrations(self)?;
        validate_relation_parents(self.store.as_ref(), &migrations.seen)?;
        apply_relation_migrations(self, migrations)
    }

    pub(super) fn save_schema_row_impl(
        &self,
        schema: &crate::catalog::SchemaRow,
    ) -> StorageBackendResult<()> {
        self.store.put(
            &single_str_key(TAG_SCHEMA, schema.name())?,
            &encode_value(schema)?,
        )
    }

    pub(super) fn drop_schema_impl(&self, name: &str) -> StorageBackendResult<()> {
        for (key, _) in self.store.scan_prefix(&key_with_tag(TAG_RELATION))? {
            if decode_relation_key(&key)?.schema == name {
                return Err(StorageBackendError::Other(format!(
                    "schema `{name}` still owns catalog relations"
                )));
            }
        }
        self.store.delete(&single_str_key(TAG_SCHEMA, name)?)
    }

    pub(super) fn load_schema_rows_impl(
        &self,
    ) -> StorageBackendResult<Vec<crate::catalog::SchemaRow>> {
        let mut rows = Vec::new();
        for (key, value) in self.store.scan_prefix(&key_with_tag(TAG_SCHEMA))? {
            let mut offset = 1;
            let name = read_str(&key, &mut offset)?;
            let schema = if value == string_value(&name) {
                crate::catalog::SchemaRow::legacy(&name)
            } else {
                decode_value::<crate::catalog::SchemaRow>(&value)?
            };
            if schema.name() != name {
                return Err(StorageBackendError::Other(format!(
                    "schema catalog key `{name}` disagrees with stored name `{}`",
                    schema.name()
                )));
            }
            rows.push(schema);
        }
        rows.sort_unstable_by(|left, right| left.name().cmp(right.name()));
        Ok(rows)
    }

    pub(super) fn drop_column_data_impl(
        &self,
        table_name: &str,
        column_name: &str,
    ) -> StorageBackendResult<()> {
        let mut batch = self.store.batch();
        for (key, value) in self.store.scan_prefix(&document_key_prefix(table_name)?)? {
            let mut document = decode_stored_document_value(&value)?;
            if document.fields_mut().remove(column_name).is_some() {
                batch.put(&key, &encode_stored_document_value(&document)?)?;
            }
        }
        drop_occurrence_field(self.store.as_ref(), batch.as_mut(), table_name, column_name)?;
        batch.delete_prefix(&posting_field_prefix(table_name, column_name)?)?;
        batch.delete_prefix(&posting_cluster_score_field_prefix(
            table_name,
            column_name,
        )?)?;
        batch.delete_prefix(&posting_cluster_positions_field_prefix(
            table_name,
            column_name,
        )?)?;
        batch.delete_prefix(&field_stats_key(table_name, column_name)?)?;
        batch.delete_prefix(&vector_field_prefix(table_name, column_name)?)?;
        batch.delete(&super::super::vector_index::summary::key(
            table_name,
            column_name,
        )?)?;
        batch.delete_prefix(&super::super::vector_index::origin::prefix(
            table_name,
            column_name,
        )?)?;
        batch.delete_prefix_allow_absent(&super::super::vector_index::origin::journal::prefix(
            table_name,
            column_name,
        )?)?;
        for prefix in populations::field_prefixes(table_name, column_name)? {
            batch.delete_prefix(&prefix)?;
        }
        drop_field_indexes(batch.as_mut(), table_name, column_name)?;
        batch.delete_prefix(&table_field_analyzer_field_prefix(table_name, column_name)?)?;
        batch.delete(&field_binding_key(table_name, column_name)?)?;
        batch.delete(&column_stats_key(table_name, column_name)?)?;
        for (key, _) in self
            .store
            .scan_prefix(&doc_length_key_prefix(table_name)?)?
        {
            let mut offset = 1;
            let _table = read_str(&key, &mut offset)?;
            let _doc_id = read_u64(&key, &mut offset)?;
            let field = read_str(&key, &mut offset)?;
            if field.eq_ignore_ascii_case(column_name) {
                batch.delete(&key)?;
            }
        }
        for (key, _) in self
            .store
            .scan_prefix(&reverse_posting_key_prefix(table_name)?)?
        {
            let mut offset = 1;
            let _table = read_str(&key, &mut offset)?;
            let _doc_id = read_u64(&key, &mut offset)?;
            let field = read_str(&key, &mut offset)?;
            if field.eq_ignore_ascii_case(column_name) {
                batch.delete(&key)?;
            }
        }
        for (key, _) in self
            .store
            .scan_prefix(&posting_document_key_prefix(table_name)?)?
        {
            let mut offset = 1;
            let _table = read_str(&key, &mut offset)?;
            let _doc_id = read_u64(&key, &mut offset)?;
            let field = read_str(&key, &mut offset)?;
            if field.eq_ignore_ascii_case(column_name) {
                batch.delete(&key)?;
            }
        }
        for row in self.load_catalog_indexes()? {
            if row.table_name == table_name && catalog_index_references_column(&row, column_name)? {
                batch.delete(&relation_key(TAG_CATALOG_INDEX, &row.relation)?)?;
                self.release_relation(batch.as_mut(), &row.relation, RelationKind::Index)?;
            }
        }
        batch.commit()
    }

    pub(super) fn rename_column_data_impl(
        &self,
        table_name: &str,
        from: &str,
        to: &str,
    ) -> StorageBackendResult<()> {
        if from == to {
            return Ok(());
        }
        let indexes = self.load_catalog_indexes()?;
        reject_diskann_field_merge(self.store.as_ref(), table_name, from, to, &indexes)?;
        let mut batch = self.store.batch();
        for (key, value) in self.store.scan_prefix(&document_key_prefix(table_name)?)? {
            let mut document = decode_stored_document_value(&value)?;
            if let Some(value) = document.fields_mut().remove(from) {
                document.fields_mut().insert(to.to_string(), value);
                batch.put(&key, &encode_stored_document_value(&document)?)?;
            }
        }
        batch_rekey_prefix_or_keep_existing(
            self.store.as_ref(),
            batch.as_mut(),
            &posting_field_prefix(table_name, from)?,
            &posting_field_prefix(table_name, to)?,
        )?;
        batch_rekey_prefix_or_keep_existing(
            self.store.as_ref(),
            batch.as_mut(),
            &posting_cluster_score_field_prefix(table_name, from)?,
            &posting_cluster_score_field_prefix(table_name, to)?,
        )?;
        batch_rekey_prefix_or_keep_existing(
            self.store.as_ref(),
            batch.as_mut(),
            &posting_cluster_positions_field_prefix(table_name, from)?,
            &posting_cluster_positions_field_prefix(table_name, to)?,
        )?;
        batch_rekey_prefix_or_keep_existing(
            self.store.as_ref(),
            batch.as_mut(),
            &field_stats_key(table_name, from)?,
            &field_stats_key(table_name, to)?,
        )?;
        rename_vector_data(self.store.as_ref(), batch.as_mut(), table_name, from, to)?;
        rename_field_indexes(self.store.as_ref(), batch.as_mut(), table_name, from, to)?;
        batch_rekey_prefix_or_keep_existing(
            self.store.as_ref(),
            batch.as_mut(),
            &table_field_analyzer_field_prefix(table_name, from)?,
            &table_field_analyzer_field_prefix(table_name, to)?,
        )?;
        if let Some(value) = self.store.get(&field_binding_key(table_name, from)?)? {
            batch_put_or_keep_existing(
                self.store.as_ref(),
                batch.as_mut(),
                &field_binding_key(table_name, to)?,
                &value,
            )?;
            batch.delete(&field_binding_key(table_name, from)?)?;
        }
        if let Some(value) = self.store.get(&column_stats_key(table_name, from)?)? {
            batch_put_or_keep_existing(
                self.store.as_ref(),
                batch.as_mut(),
                &column_stats_key(table_name, to)?,
                &value,
            )?;
            batch.delete(&column_stats_key(table_name, from)?)?;
        }
        rename_occurrence_field(self.store.as_ref(), batch.as_mut(), table_name, from, to)?;
        rename_document_scoped_fts_fields(self, batch.as_mut(), table_name, from, to)?;
        for row in indexes {
            if row.table_name != table_name {
                continue;
            }
            if let Some(columns_json) = catalog_index_rename_column(&row, from, to)? {
                batch.put(
                    &relation_key(TAG_CATALOG_INDEX, &row.relation)?,
                    &encode_value(&StoredCatalogIndex {
                        index_type: row.index_type,
                        table_name: row.table_name,
                        columns_json,
                        parameters_json: row.parameters_json,
                        definition_json: row.definition_json,
                    })?,
                )?;
            }
        }
        batch.commit()
    }
}
