//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Retain value-index caches and provider handles for execution-owned index selection and lookup.
//!
//! Catalog policy selects column accelerators and named expression indexes. Query hydration retains a bounded cache; DDL and repair may publish durable postings. Execution owns predicate eligibility, NULL handling, stored-key maintenance and result construction through [`ValueIndexCache`].

use std::collections::{BTreeMap, BTreeSet};
use uqa_execution::schema::indexes::progress::IndexBuildProgress;

use uqa_core::{DocId, PostingList, Predicate, Value};
pub(crate) use uqa_execution::catalog::index::value::ValueIndexCache;
use uqa_storage::ValueIndexKey;

mod keys;
mod rebuild;

use crate::{SQLError, StorageBackendError, StorageBackendResult, TableState};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum MissingValueIndexMode {
    /// Build a bounded cache from the pinned document snapshot without publishing durable postings. The cache may use temporary spill; a query cache miss never upgrades the database read transaction to a writer.
    MemoryOnly,
    /// Materialize the complete durable posting set when it is absent. Only
    /// DDL and the explicit open-time repair boundary may use this mode.
    Persist,
}

#[derive(Debug, Default, PartialEq, Eq)]
struct PersistentValueIndexRepairPlan {
    /// Legacy unqualified table keys whose complete durable posting sets must
    /// be removed before their canonical counterparts are rebuilt.
    aliases: BTreeSet<String>,
    /// Canonical tables whose durable marker fields differ from catalog policy
    /// or which had a legacy alias.
    tables: BTreeSet<String>,
    /// Durable retry markers written by a catalog migration. They are cleared
    /// in the same transaction, and only after every requested repair succeeds.
    pending: BTreeSet<(String, ValueIndexKey)>,
}

impl PersistentValueIndexRepairPlan {
    fn is_empty(&self) -> bool {
        self.aliases.is_empty() && self.tables.is_empty() && self.pending.is_empty()
    }
}

fn unqualified_relation_key(qualified: &str) -> Option<&str> {
    let mut quoted = false;
    let mut chars = qualified.char_indices().peekable();
    while let Some((index, ch)) = chars.next() {
        if ch == '"' {
            if quoted && chars.peek().is_some_and(|(_, next)| *next == '"') {
                chars.next();
            } else {
                quoted = !quoted;
            }
        } else if ch == '.' && !quoted {
            return Some(&qualified[index + 1..]);
        }
    }
    None
}

impl crate::Engine {
    pub(crate) fn persistent_value_index_backend(
        &self,
        table: &TableState,
    ) -> Option<&dyn uqa_storage::PersistentStorageBackend> {
        if table.persistence == uqa_sql::ast::RelationPersistence::Temporary {
            return None;
        }
        self.storage
            .backend
            .as_deref()
            .filter(|backend| backend.persists_btree_indexes())
    }

    pub(crate) fn value_index_scan_key(
        &self,
        table: &str,
        field: &ValueIndexKey,
        predicate: &Predicate,
    ) -> Result<Option<PostingList>, SQLError> {
        let state = self.require_table(table)?;
        self.value_index_scan_state(table, &state, field, predicate, None)
    }

    pub(crate) fn visit_value_index_equal(
        &self,
        table: &str,
        field: &ValueIndexKey,
        value: &Value,
        visit: &mut dyn FnMut(DocId) -> Result<(), SQLError>,
    ) -> Result<bool, SQLError> {
        self.visit_value_index_key(table, field, &Predicate::Equals(value.clone()), visit)
    }

    pub(crate) fn visit_value_index_key(
        &self,
        table: &str,
        field: &ValueIndexKey,
        predicate: &Predicate,
        visit: &mut dyn FnMut(DocId) -> Result<(), SQLError>,
    ) -> Result<bool, SQLError> {
        let state = self.require_table(table)?;
        self.visit_value_index_key_state(table, &state, field, predicate, visit)
    }

    pub(crate) fn visit_value_index_key_state(
        &self,
        table: &str,
        state: &std::sync::Arc<TableState>,
        field: &ValueIndexKey,
        predicate: &Predicate,
        visit: &mut dyn FnMut(DocId) -> Result<(), SQLError>,
    ) -> Result<bool, SQLError> {
        if !state.value_indexes.read().contains_key(field) {
            let selected = self
                .value_index_probe_backend(table, state, field)
                .map_err(|error| {
                    uqa_execution::storage_errors::storage_error(
                        "select stored value index",
                        &error,
                    )
                })?;
            if let Some((name, backend)) = selected {
                if uqa_execution::catalog::index::value::visit_durable(
                    backend, &name, field, predicate, visit,
                )? {
                    return Ok(true);
                }
            }
        }
        Ok(self
            .read_value_index_state(table, state, field, |index| {
                Ok(index
                    .visit_key_candidates_with_catalog(
                        predicate,
                        Some(self),
                        &self.query_retention_control()?,
                        visit,
                    )?
                    .then_some(()))
            })?
            .is_some())
    }

    pub(crate) fn value_index_query_scan(
        &self,
        table: &str,
        field: &str,
        predicate: &Predicate,
    ) -> Result<Option<PostingList>, SQLError> {
        let read = self.serializable_table_read(table)?;
        let state = self.require_query_table(table)?;
        self.value_index_scan_state(
            table,
            &state,
            &ValueIndexKey::Column(field.into()),
            predicate,
            read.as_ref(),
        )
    }

    fn column_scan_source(
        &self,
        table: &str,
        state: &TableState,
        field: &ValueIndexKey,
    ) -> Result<uqa_execution::cumulative::access::ScanSource, SQLError> {
        use uqa_execution::cumulative::access::ScanSource;
        if !self.session.track_counts() {
            return Ok(ScanSource::Direct);
        }
        let select = || -> StorageBackendResult<_> {
            let Some(name) = self.try_resolve_query_table_name(table)? else {
                return Ok(None);
            };
            Ok(self.physical_index_definitions()?.field_scan_owner(
                &name,
                state.object_id(),
                &state.columns.snapshot(),
                field,
            ))
        };
        select()
            .map(|owner| owner.map_or(ScanSource::Direct, ScanSource::index))
            .map_err(|error| {
                uqa_execution::storage_errors::storage_error(
                    "bind a selected index to its declaration",
                    &error,
                )
            })
    }

    pub(crate) fn ordered_column_read(
        &self,
        table: &str,
        column: &str,
        predicate: &Predicate,
        descending: bool,
    ) -> Result<Option<uqa_execution::query::indexed_filter::OrderedIndexRead>, SQLError> {
        let Some((low, high)) = uqa_execution::catalog::index::value::ordered_interval(predicate)
        else {
            return Ok(None);
        };
        let state = self.require_query_table(table)?;
        let field = ValueIndexKey::Column(column.into());
        let mut cursor = None;
        if !state.value_indexes.read().contains_key(&field) {
            let access = self
                .value_index_probe_backend(table, &state, &field)
                .map_err(|error| {
                    uqa_execution::storage_errors::storage_error(
                        "select ordered value index",
                        &error,
                    )
                })?;
            if let Some((name, backend)) = access {
                cursor = backend
                    .ordered_btree_range(&name, &field, low, high, descending)
                    .map_err(|error| {
                        uqa_execution::storage_errors::storage_error(
                            "open ordered value index",
                            &error,
                        )
                    })?;
            }
        }
        if cursor.is_none() {
            cursor = self.read_value_index_state(table, &state, &field, |index| {
                index.ordered_range(predicate, descending, &self.query_retention_control()?)
            })?;
        }
        let Some(cursor) = cursor else {
            return Ok(None);
        };
        if let Some(read) = self.serializable_table_read(table)? {
            read.observe_column_index(&state.columns.snapshot(), &field, predicate)?;
        }
        Ok(Some(
            uqa_execution::query::indexed_filter::OrderedIndexRead {
                cursor,
                source: self.column_scan_source(table, &state, &field)?,
            },
        ))
    }

    pub(crate) fn value_index_query_visit(
        &self,
        table: &str,
        field: &str,
        predicate: &Predicate,
        visit: &mut dyn FnMut(DocId) -> Result<(), SQLError>,
    ) -> Result<Option<uqa_execution::cumulative::access::ScanSource>, SQLError> {
        let read = self.serializable_table_read(table)?;
        let state = self.require_query_table(table)?;
        let field = ValueIndexKey::Column(field.into());
        let columns = state.columns.snapshot();
        let selected = || self.column_scan_source(table, &state, &field);
        if !state.value_indexes.read().contains_key(&field) {
            if let Some((name, backend)) = self
                .value_index_probe_backend(table, &state, &field)
                .map_err(|error| {
                    uqa_execution::storage_errors::storage_error(
                        "select stored value index",
                        &error,
                    )
                })?
            {
                if uqa_execution::catalog::index::value::visit_durable(
                    backend, &name, &field, predicate, visit,
                )? {
                    if let Some(read) = &read {
                        read.observe_column_index(&columns, &field, predicate)?;
                    }
                    return selected().map(Some);
                }
            }
        }
        self.read_value_index_state(table, &state, &field, |index| {
            index
                .visit_observing_with_catalog(
                    predicate,
                    Some(self),
                    &self.query_retention_control()?,
                    || {
                        if let Some(read) = &read {
                            read.observe_column_index(&columns, &field, predicate)?;
                        }
                        Ok(())
                    },
                    visit,
                )
                .map(|supported| supported.then_some(()))
        })?
        .map(|()| selected())
        .transpose()
    }

    pub(crate) fn value_index_scan_state(
        &self,
        table: &str,
        t: &std::sync::Arc<TableState>,
        field: &ValueIndexKey,
        predicate: &Predicate,
        read: Option<&uqa_execution::serializable::SerializableRelationRead>,
    ) -> Result<Option<PostingList>, SQLError> {
        let observed = read.map(|read| (read, t.columns.snapshot()));
        if !t.value_indexes.read().contains_key(field) {
            if let Some(posting) = self
                .probe_value_index_state(table, t, field, predicate)
                .map_err(|error| {
                    uqa_execution::storage_errors::storage_error("probe stored value index", &error)
                })?
            {
                if let Some((read, columns)) = &observed {
                    read.observe_column_index(columns, field, predicate)?;
                }
                return Ok(Some(posting));
            }
        }
        self.read_value_index_state(table, t, field, |index| {
            index.scan_observing_with_catalog(
                predicate,
                Some(self),
                &self.query_retention_control()?,
                || {
                    if let Some((read, columns)) = &observed {
                        read.observe_column_index(columns, field, predicate)?;
                    }
                    Ok(())
                },
            )
        })
    }

    /// Bind a provider probe only to the current table handle and its catalog-selected search keys. Detached table snapshots retain their own readers and cannot use this session's backend.
    fn probe_value_index_state(
        &self,
        table: &str,
        state: &std::sync::Arc<TableState>,
        field: &ValueIndexKey,
        predicate: &Predicate,
    ) -> StorageBackendResult<Option<PostingList>> {
        let Some((name, backend)) = self.value_index_probe_backend(table, state, field)? else {
            return Ok(None);
        };
        uqa_execution::catalog::index::value::probe_durable(backend, &name, field, predicate)
    }

    fn value_index_probe_backend(
        &self,
        table: &str,
        state: &std::sync::Arc<TableState>,
        field: &ValueIndexKey,
    ) -> StorageBackendResult<Option<(String, &dyn uqa_storage::PersistentStorageBackend)>> {
        let Some(backend) = self.persistent_value_index_backend(state) else {
            return Ok(None);
        };
        let Some(name) = self.try_resolve_query_table_name(table)? else {
            return Ok(None);
        };
        let Some(live) = self.try_table(&name)? else {
            return Ok(None);
        };
        if !std::sync::Arc::ptr_eq(&live, state) {
            return Ok(None);
        }
        if !self
            .physical_index_definitions()?
            .search_fields(
                &name,
                &state.columns.snapshot(),
                &state.key_constraints.snapshot(),
            )
            .contains(field)
        {
            return Ok(None);
        }
        Ok(Some((name, backend)))
    }

    /// Read an accelerator belonging to the caller's selected table, hydrating
    /// that same view before handing it to the execution-owned reader.
    pub(crate) fn read_value_index_state<T>(
        &self,
        table: &str,
        t: &std::sync::Arc<TableState>,
        field: &ValueIndexKey,
        read: impl FnOnce(&ValueIndexCache) -> Result<Option<T>, SQLError>,
    ) -> Result<Option<T>, SQLError> {
        {
            let indexes = t.value_indexes.read();
            if let Some(index) = indexes.get(field) {
                return read(&index);
            };
        }
        if !self
            .ensure_query_value_index(table, t, field)
            .map_err(|error| {
                uqa_execution::storage_errors::storage_error("build value index", &error)
            })?
        {
            return Ok(None);
        }
        let indexes = t.value_indexes.read();
        let selected = indexes.get(field);
        match selected {
            Some(index) => read(&index),
            None => Ok(None),
        }
    }

    /// Estimate a predicate from a retained accelerator or a direct durable equality probe. A cold supported equality reads only its matching candidates instead of hydrating the complete field.
    pub(crate) fn value_index_cardinality(
        &self,
        table: &str,
        field: &str,
        predicate: &Predicate,
    ) -> Result<Option<usize>, SQLError> {
        self.value_index_key_cardinality(table, &ValueIndexKey::Column(field.into()), predicate)
    }

    pub(crate) fn value_index_key_cardinality(
        &self,
        table: &str,
        field: &ValueIndexKey,
        predicate: &Predicate,
    ) -> Result<Option<usize>, SQLError> {
        let table_state = self.require_query_table(table)?;
        {
            let indexes = table_state.value_indexes.read();
            if let Some(index) = indexes.get(field) {
                return index.estimate_cardinality(predicate, &self.query_retention_control()?);
            };
        }
        if let Some(posting) = self
            .probe_value_index_state(table, &table_state, field, predicate)
            .map_err(|error| {
                uqa_execution::storage_errors::storage_error("probe stored value index", &error)
            })?
        {
            return Ok(Some(posting.len()));
        }
        if !self
            .ensure_query_value_index(table, &table_state, field)
            .map_err(|error| SQLError::Internal(format!("build value index: {error}")))?
        {
            return Ok(None);
        }
        let control = self.query_retention_control()?;
        let cardinality = table_state
            .value_indexes
            .read()
            .get(field)
            .map(|index| index.estimate_cardinality(predicate, &control))
            .transpose()?;
        Ok(cardinality.flatten())
    }

    /// Return whether a retained accelerator or durable probe answers this predicate. Unsupported durable probes retain the read-only hydration path.
    pub(crate) fn value_index_supports(
        &self,
        table: &str,
        field: &str,
        predicate: &Predicate,
    ) -> StorageBackendResult<bool> {
        let field = &ValueIndexKey::Column(field.into());
        let Some(table_name) = self.try_resolve_query_table_name(table)? else {
            return Ok(false);
        };
        let Some(table) = self.try_query_table(&table_name)? else {
            return Ok(false);
        };
        if !table.value_indexes.read().contains_key(field)
            && self
                .probe_value_index_state(&table_name, &table, field, predicate)?
                .is_some()
        {
            return Ok(true);
        }
        if !self.ensure_query_value_index(&table_name, &table, field)? {
            return Ok(false);
        }
        let supported = table
            .value_indexes
            .read()
            .get(field)
            .is_some_and(|index| index.supports(predicate));
        Ok(supported)
    }

    /// Bind coverage to the live table and its declared indexes. A cold reader
    /// can decline the projection and fetch the selected documents without
    /// hydrating a complete field for a bounded equality probe.
    pub(crate) fn prepare_index_only_read(
        &self,
        name: &str,
        table: &std::sync::Arc<dyn uqa_execution::query::table_read::TableRead>,
        fields: &[String],
    ) -> Result<bool, SQLError> {
        if !self.index_only_scans_enabled() {
            return Ok(false);
        }
        let prepare = || -> StorageBackendResult<bool> {
            let Some(table_name) = self.try_resolve_query_table_name(name)? else {
                return Ok(false);
            };
            let Some(live) = self.try_table(&table_name)? else {
                return Ok(false);
            };
            if !std::ptr::addr_eq(std::sync::Arc::as_ptr(&live), std::sync::Arc::as_ptr(table)) {
                return Ok(false);
            }
            {
                let indexes = live.value_indexes.read();
                if fields
                    .iter()
                    .all(|field| indexes.contains_key(&ValueIndexKey::Column(field.clone())))
                {
                    return Ok(true);
                }
            }
            let declared = self.value_indexable_fields_in_state(&table_name, &live)?;
            Ok(fields.iter().all(|field| {
                declared
                    .iter()
                    .any(|key| matches!(key, ValueIndexKey::Column(name) if name == field))
            }))
        };
        prepare().map_err(|error| {
            uqa_execution::storage_errors::storage_error("prepare index-only read", &error)
        })
    }

    fn ensure_query_value_index(
        &self,
        table_name: &str,
        table: &std::sync::Arc<TableState>,
        field: &ValueIndexKey,
    ) -> StorageBackendResult<bool> {
        if table.value_indexes.read().contains_key(field) {
            return Ok(true);
        }
        if let Some(live) = self.try_table(table_name)? {
            if std::sync::Arc::ptr_eq(&live, table) {
                return self.ensure_value_index(table_name, field);
            }
        }
        let Some(table_name) = self.try_resolve_query_table_name(table_name)? else {
            return Ok(false);
        };
        if !self
            .value_indexable_fields_in_state(&table_name, table)?
            .iter()
            .any(|name| name == field)
        {
            return Ok(false);
        }
        let built = self.hydrate_value_index_cache(&table_name, table, field, None)?;
        table.value_indexes.write().insert(field.clone(), built)?;
        Ok(true)
    }

    /// Hydrate one value index from durable postings when available. A missing
    /// durable marker is satisfied by an in-memory build only; query execution
    /// must not turn a deferred read transaction into a writer.
    fn ensure_value_index(&self, table: &str, field: &ValueIndexKey) -> StorageBackendResult<bool> {
        self.ensure_value_index_with_mode(table, field, MissingValueIndexMode::MemoryOnly, None)
    }

    /// DDL/open-repair counterpart of [`Engine::ensure_value_index`].
    fn ensure_persistent_value_index(
        &self,
        table: &str,
        field: &ValueIndexKey,
    ) -> StorageBackendResult<bool> {
        self.ensure_value_index_with_mode(table, field, MissingValueIndexMode::Persist, None)
    }

    fn ensure_value_index_with_mode(
        &self,
        table: &str,
        field: &ValueIndexKey,
        mode: MissingValueIndexMode,
        progress: Option<&dyn IndexBuildProgress>,
    ) -> StorageBackendResult<bool> {
        let Some(table_name) = self.try_resolve_table_name(table)? else {
            return Ok(false);
        };
        let Some(t) = self.try_table(&table_name)? else {
            return Ok(false);
        };
        let memory_index_exists = t.value_indexes.read().contains_key(field);
        if !self
            .value_indexable_fields(&table_name)?
            .iter()
            .any(|name| name == field)
        {
            return Ok(false);
        }

        let persistent_backend = self.persistent_value_index_backend(&t);
        if mode == MissingValueIndexMode::MemoryOnly {
            if !memory_index_exists {
                let built =
                    self.hydrate_value_index_cache(&table_name, &t, field, persistent_backend)?;
                t.value_indexes
                    .write()
                    .insert_if_absent(field.clone(), built)?;
            }
            return Ok(true);
        }
        let persisted = persistent_backend
            .map(|backend| backend.load_btree_index(&table_name, field))
            .transpose()?
            .flatten();
        let durable_index_missing = persistent_backend.is_some() && persisted.is_none();
        if memory_index_exists
            && (mode == MissingValueIndexMode::MemoryOnly || !durable_index_missing)
        {
            return Ok(true);
        }
        let (values, support_changed, repair_delta) = if let Some(values) = persisted {
            let mut persisted_ids = values.iter().map(|(doc_id, _)| *doc_id).collect::<Vec<_>>();
            persisted_ids.sort_unstable();
            let mut document_ids = t.document_store.read().doc_ids()?;
            document_ids.sort_unstable();
            if persisted_ids == document_ids {
                (values, false, None)
            } else {
                // Keep every posting that still has an authoritative document
                // and parse only documents whose posting is missing. Historical
                // inconsistencies are normally sparse; rebuilding the complete
                // field could otherwise parse gigabytes to repair one row.
                let document_id_set = document_ids.iter().copied().collect::<BTreeSet<_>>();
                let mut present = BTreeSet::new();
                let mut repaired = Vec::with_capacity(document_ids.len());
                let mut stale = Vec::new();
                for (doc_id, value) in values {
                    if document_id_set.contains(&doc_id) {
                        present.insert(doc_id);
                        repaired.push((doc_id, value));
                    } else {
                        stale.push(doc_id);
                    }
                }
                let missing = document_ids
                    .into_iter()
                    .filter(|doc_id| !present.contains(doc_id))
                    .collect::<Vec<_>>();
                let missing =
                    self.project_value_index_rows(&t, &table_name, field, &missing, progress)?;
                repaired.extend(missing.iter().cloned());
                repaired.sort_unstable_by_key(|(doc_id, _)| *doc_id);
                (repaired, true, Some((stale, missing)))
            }
        } else {
            (
                self.project_value_index_rows(
                    &t,
                    &table_name,
                    field,
                    &{
                        let ids = t.document_store.read().doc_ids()?;
                        ids
                    },
                    progress,
                )?,
                true,
                None,
            )
        };
        if support_changed && mode == MissingValueIndexMode::Persist {
            if let Some(backend) = persistent_backend {
                if let Some((stale, missing)) = repair_delta.as_ref() {
                    backend.repair_btree_index(&table_name, field, &values, stale, missing)?;
                } else {
                    backend.replace_btree_index(&table_name, field, &values)?;
                }
            }
        }
        if !memory_index_exists || support_changed {
            let built = self.build_value_index(&table_name, &t, field, values, progress)?;
            let mut indexes = t.value_indexes.write();
            if support_changed {
                indexes.insert(field.clone(), built)?;
            } else {
                indexes.insert_if_absent(field.clone(), built)?;
            }
        }
        Ok(true)
    }

    /// Reconcile one table's in-memory and durable indexes with its current
    /// PRIMARY KEY / UNIQUE / catalog-btree policy.
    pub(crate) fn refresh_value_indexes_for_table(&self, table: &str) -> StorageBackendResult<()> {
        self.refresh_value_indexes_for_build(table, None)
    }

    pub(crate) fn rebuild_rewritten_indexes(
        &self,
        name: &str,
        table: &TableState,
        rebuilt: &mut dyn FnMut() -> StorageBackendResult<()>,
    ) -> StorageBackendResult<()> {
        let _owner = self.index_owner_guard(table).map_err(|error| {
            uqa_execution::storage_errors::catalog_read_error("index owner", error)
        })?;
        let backend = self.persistent_value_index_backend(table);
        self.physical_index_definitions()?.rebuild_relation(
            name,
            &table.columns.snapshot(),
            self.value_indexable_fields_in_state(name, table)?,
            |fields| self.rebuild_value_indexes(name, table, fields, backend, None),
            rebuilt,
        )
    }

    pub(crate) fn refresh_value_indexes_for_build(
        &self,
        table: &str,
        target: Option<(
            &uqa_sql::catalog::index::IndexCatalogIdentity,
            &dyn IndexBuildProgress,
        )>,
    ) -> StorageBackendResult<()> {
        let table_name = self
            .try_resolve_table_name(table)?
            .ok_or_else(|| StorageBackendError::Other(format!("table `{table}` does not exist")))?;
        let t = self.try_table(&table_name)?.ok_or_else(|| {
            StorageBackendError::Other(format!("table `{table_name}` does not exist"))
        })?;
        let selected = match target {
            Some((index, progress)) => self
                .physical_index_definitions()?
                .build_key(&table_name, index, &t.columns.snapshot())
                .map(|key| (key, progress)),
            None => None,
        };
        let for_field = |field: &ValueIndexKey| {
            selected
                .as_ref()
                .filter(|(key, _)| key == field)
                .map(|(_, progress)| *progress)
        };
        let desired = self.value_indexable_fields(&table_name)?;
        let mut stale: Vec<ValueIndexKey> = t
            .value_indexes
            .read()
            .keys()
            .filter(|field| !desired.contains(field))
            .cloned()
            .collect();
        let persistent_backend = self.persistent_value_index_backend(&t);
        let mut persisted_fields = BTreeSet::new();
        if let Some(backend) = persistent_backend {
            for field in backend.btree_index_fields(&table_name)? {
                if !desired.contains(&field) && !stale.contains(&field) {
                    stale.push(field);
                } else {
                    persisted_fields.insert(field);
                }
            }
            for field in &stale {
                backend.drop_btree_index(&table_name, field)?;
                persisted_fields.remove(field);
            }
        }
        let carried = self.value_index_carried_fields(&table_name, &t)?;
        {
            let mut indexes = t.value_indexes.write();
            indexes.retain(|field| desired.contains(field))?;
            // An index definition may have turned a carried column into a search key, or the reverse.
            for (field, mut index) in indexes.iter_mut() {
                let carry = carried.contains(field);
                if index.is_carried() != carry {
                    index.set_use(field.name(), carry);
                }
            }
        }

        if let Some(backend) = persistent_backend {
            let missing = desired
                .iter()
                .filter(|field| !persisted_fields.contains(*field))
                .cloned()
                .collect::<Vec<_>>();
            self.rebuild_value_indexes(
                &table_name,
                &t,
                &missing,
                Some(backend),
                selected.as_ref().map(|(key, progress)| (key, *progress)),
            )?;
            for field in desired
                .iter()
                .filter(|field| persisted_fields.contains(*field))
            {
                self.ensure_value_index_with_mode(
                    &table_name,
                    field,
                    MissingValueIndexMode::Persist,
                    for_field(field),
                )?;
            }
        } else {
            for field in desired {
                self.ensure_value_index_with_mode(
                    &table_name,
                    &field,
                    MissingValueIndexMode::Persist,
                    for_field(&field),
                )?;
            }
        }
        Ok(())
    }

    /// Reconcile durable value indexes at the explicit database-open repair
    /// boundary. A read-only preflight keeps the normal open/session path out
    /// of `SQLite`'s single-writer lane. Only an observed missing/stale marker,
    /// pending structural repair, or pre-canonicalization alias opens the writer
    /// transaction, where the plan is recomputed against the pinned snapshot
    /// before making any changes.
    pub(crate) fn repair_persistent_value_indexes_on_open(&self) -> StorageBackendResult<()> {
        if self.persistent_value_index_repair_plan()?.is_empty() {
            return Ok(());
        }
        self.with_implicit_storage_transaction(|engine| {
            // Waiting for the writer reservation may have made the preflight
            // stale. Recompute after the transaction has refreshed its pinned
            // catalog/data snapshot and mutate only what is still divergent.
            let plan = engine.persistent_value_index_repair_plan()?;
            let Some(backend) = engine
                .storage
                .backend
                .as_ref()
                .filter(|backend| backend.persists_btree_indexes())
            else {
                return Ok(());
            };
            for alias in &plan.aliases {
                for field in backend.btree_index_fields(alias)? {
                    backend.drop_btree_index(alias, &field)?;
                }
            }
            for table in &plan.tables {
                engine.refresh_value_indexes_for_table(table)?;
            }
            for (table, field) in &plan.pending {
                if !plan.tables.contains(table) {
                    let should_exist = engine.try_table(table)?.is_some()
                        && engine
                            .value_indexable_fields(table)?
                            .iter()
                            .any(|candidate| candidate == field);
                    if should_exist {
                        engine.ensure_persistent_value_index(table, field)?;
                    } else {
                        backend.drop_btree_index(table, field)?;
                    }
                }
                backend.clear_btree_index_repair(table, field)?;
            }
            Ok(())
        })
    }

    fn persistent_value_index_repair_plan(
        &self,
    ) -> StorageBackendResult<PersistentValueIndexRepairPlan> {
        let Some(backend) = self
            .storage
            .backend
            .as_ref()
            .filter(|backend| backend.persists_btree_indexes())
        else {
            return Ok(PersistentValueIndexRepairPlan::default());
        };

        let mut plan = PersistentValueIndexRepairPlan {
            pending: backend.btree_index_repairs()?.into_iter().collect(),
            ..PersistentValueIndexRepairPlan::default()
        };
        for table in self.table_names_in_execution()? {
            let desired: BTreeSet<ValueIndexKey> =
                self.value_indexable_fields(&table)?.into_iter().collect();
            let actual: BTreeSet<ValueIndexKey> =
                backend.btree_index_fields(&table)?.into_iter().collect();
            let mut has_legacy_alias = false;
            if let Some(alias) = unqualified_relation_key(&table) {
                if !backend.btree_index_fields(alias)?.is_empty() {
                    has_legacy_alias = true;
                    plan.aliases.insert(alias.to_string());
                }
            }
            if actual != desired || has_legacy_alias {
                plan.tables.insert(table);
            }
        }
        Ok(plan)
    }

    /// Restore hot accelerators directly from rolled-back postings. Recovery can hold the transaction mutex, so it must never bind SQL expressions or execute callbacks; missing indexes remain cold until the next statement.
    /// Drop the in-memory value indexes of every durable table after a rollback. The table catalog reload that follows every rollback builds a new state for each durable table, without indexes, so reloading them from storage beforehand was thrown away: a query builds the indexes it needs again from the snapshot it reads. Dropping them here keeps the earlier states from serving rolled-back keys when that reload fails. A temporary table's indexes are restored with its data snapshot instead, and a memory-only engine restores every table that way.
    pub(crate) fn drop_persistent_value_indexes(&self) -> StorageBackendResult<()> {
        if self.storage.backend.is_none() {
            return Ok(());
        }
        let tables = self
            .storage
            .tables
            .read()
            .values()
            .cloned()
            .collect::<Vec<_>>();
        for table in tables {
            if table.persistence != uqa_sql::ast::RelationPersistence::Temporary {
                table.value_indexes.write().clear()?;
            }
        }
        Ok(())
    }

    /// Use the resolved table generation already held by the row writer. Resolving its name again under the store write lock can re-enter snapshot refresh and try to replace the same store.
    /// `unused` names the namespace in which no document ever had `doc_id`, so that the document's entries replace none.
    pub(crate) fn persist_value_indexes_apply_write(
        &self,
        table_name: &str,
        state: &TableState,
        doc_id: DocId,
        new: Option<&BTreeMap<ValueIndexKey, Value>>,
        unused: Option<uqa_storage::document_store::identifiers::DocumentIdNamespace>,
    ) -> Result<(), SQLError> {
        let Some(backend) = self.persistent_value_index_backend(state) else {
            return Ok(());
        };
        match (new, unused) {
            (Some(new), Some(namespace)) => {
                backend.apply_unused_btree_index_write(table_name, doc_id, new, namespace)
            }
            (new, _) => backend.apply_btree_index_write(table_name, doc_id, new),
        }
        .map_err(|err| SQLError::Internal(format!("btree index write failed: {err}")))
    }

    /// TRUNCATE keeps index definitions installed but removes all postings.
    pub(crate) fn value_indexes_truncate(
        &self,
        table: &str,
        t: &TableState,
    ) -> Result<(), SQLError> {
        let table_name = self
            .try_resolve_table_name(table)
            .map_err(|err| SQLError::Internal(format!("resolve value-index table: {err}")))?
            .ok_or_else(|| SQLError::UnknownTable(table.to_string()))?;
        if let Some(backend) = self.persistent_value_index_backend(t) {
            backend
                .clear_btree_indexes(&table_name)
                .map_err(|err| SQLError::Internal(format!("btree truncate failed: {err}")))?;
        }
        for mut index in t.value_indexes.write().values_mut() {
            index.clear();
        }
        Ok(())
    }

    /// Release the catalog and key-map guards before ordering captured inputs.
    pub(crate) fn prepare_value_index_change<'a>(
        &self,
        table: &str,
        state: &TableState,
        id: DocId,
        values: Option<&'a BTreeMap<ValueIndexKey, Value>>,
    ) -> Result<uqa_execution::catalog::index::value::PreparedValueChange<'a>, SQLError> {
        let definitions = self.physical_index_definitions().map_err(|error| {
            uqa_execution::storage_errors::storage_error("select ordered indexes", &error)
        })?;
        let orders = definitions.capture_orders(table, &state.value_indexes.read());
        orders.prepare(
            id,
            values,
            &state.columns.snapshot(),
            self,
            &self.query_retention_control()?,
        )
    }

    pub(crate) fn publish_value_index_change(
        &self,
        state: &TableState,
        change: Option<uqa_execution::catalog::index::value::PreparedValueChange<'_>>,
    ) -> Result<(), SQLError> {
        if let Some(change) = change {
            let control = self.query_retention_control()?;
            change.publish(&mut state.value_indexes.write(), &control)?;
        }
        Ok(())
    }

    /// Names of every built value-index field, or `None` when no index
    /// is built. Known-new writes use this instead of
    /// [`Engine::value_indexes_old_values`], because a document id that
    /// was never stored has no previous values worth a storage lookup.
    pub(crate) fn value_indexes_built_fields(t: &TableState) -> Option<Vec<ValueIndexKey>> {
        let indexes = t.value_indexes.read();
        if indexes.is_empty() {
            return None;
        }
        Some(indexes.keys().cloned().collect())
    }

    /// Read the actual cached keys, which may differ from re-evaluating a replaced immutable function on the old document.
    pub(crate) fn value_indexes_old_values(
        &self,
        t: &TableState,
        doc_id: DocId,
    ) -> Result<Option<BTreeMap<ValueIndexKey, Value>>, SQLError> {
        let indexes = t.value_indexes.read();
        if indexes.is_empty() {
            return Ok(None);
        }
        let control = self.query_retention_control()?;
        indexes
            .iter()
            .map(|(field, index)| {
                Ok((
                    field.clone(),
                    index
                        .stored_value(doc_id, &control)?
                        .map_or(Value::Null, std::borrow::Cow::into_owned),
                ))
            })
            .collect::<Result<_, SQLError>>()
            .map(Some)
    }

    /// Drop every built index for the table (TRUNCATE, bulk reloads,
    /// store replacement, schema changes).
    pub(crate) fn value_indexes_clear(t: &TableState) -> StorageBackendResult<()> {
        t.value_indexes.write().clear()
    }
}

#[cfg(test)]
mod tests;
