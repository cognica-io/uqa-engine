//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{BTreeMap, Engine, RelationIdentity, StorageBackendResult, Value};
use uqa_graph::GraphStore as _;
use uqa_storage::catalog::path_index;

mod catalog_oids;
mod sequence_reservations;
mod snapshots;

/// Direct calls supply source text. SQL cursors retain the parsed query and its write progress.
pub(crate) enum CypherRequest<'a> {
    Text {
        query: &'a str,
        params: BTreeMap<String, Value>,
    },
    Parsed {
        query: &'a uqa_graph::cypher::CypherQuery,
        params: &'a BTreeMap<String, Value>,
        cursor: Option<&'a mut uqa_graph::cypher::WriteCursor>,
    },
}

fn graph_store_error(
    error: impl std::error::Error + Send + Sync + 'static,
) -> super::StorageBackendError {
    super::StorageBackendError::backend("graph", error)
}

impl Engine {
    pub fn create_graph(&self, name: impl Into<String>) -> StorageBackendResult<bool> {
        let name = name.into();
        self.with_implicit_graph_transaction(|engine| engine.create_graph_inner(&name))
    }

    fn create_graph_inner(&self, name: &str) -> StorageBackendResult<bool> {
        use uqa_graph::GraphStore as _;
        self.synchronize_catalog_registries()?;
        let mut candidate = self
            .graph_write_candidate(name, true)?
            .expect("create candidate");
        if candidate.has_graph(name).map_err(graph_store_error)? {
            return Ok(false);
        }
        candidate.create_graph(name).map_err(graph_store_error)?;
        let published = self.publish_graph_candidate(candidate)?;
        self.durable.graphs.write().insert(name, published)?;
        self.note_catalog_registry_changed();
        Ok(true)
    }

    /// Drop a named graph. No-op when the graph is missing.
    pub fn drop_graph(&self, name: &str) -> StorageBackendResult<bool> {
        self.with_implicit_graph_transaction(|engine| engine.drop_graph_inner(name))
    }

    fn drop_graph_inner(&self, name: &str) -> StorageBackendResult<bool> {
        self.synchronize_catalog_registries()?;
        let Some(mut store) = self.graph_write_candidate(name, false)? else {
            return Ok(false);
        };
        let labels = store
            .graph_labels(name)
            .map_err(graph_store_error)?
            .into_iter()
            .map(|label| label.name)
            .collect::<Vec<_>>();
        uqa_execution::schema::deletion::drop_graph_label_dependents(
            &uqa_execution::schema::deletion::CatalogRemovalInputs::catalog_removal_context(self),
            name,
            &labels,
        )
        .map_err(|error| super::StorageBackendError::Other(error.to_string()))?;
        store.drop_graph(name).map_err(graph_store_error)?;
        self.invalidate_graph_path_indexes(name)?;
        self.publish_graph_candidate(store)?;
        self.forget_graph_oids(name)?;
        self.durable.graphs.write().remove(name)?;
        self.note_catalog_registry_changed();
        Ok(true)
    }

    /// Return every named graph registered on this engine in sorted order.
    pub fn list_graphs(&self) -> StorageBackendResult<Vec<String>> {
        self.with_direct_query_snapshot(true, Self::graph_names_in_execution, graph_store_error)
    }

    pub(crate) fn graph_names_in_execution(&self) -> StorageBackendResult<Vec<String>> {
        self.synchronize_catalog_registries()?;
        self.observe_graph_definition(
            uqa_storage::catalog::graph_observations::GraphDefinitionKind::NamedGraph,
            None,
        )?;
        Ok(self.visible_graph_handles()?.keys().cloned().collect())
    }

    /// Return `true` when a graph with `name` is registered.
    pub fn has_graph(&self, name: &str) -> StorageBackendResult<bool> {
        self.with_direct_query_snapshot(
            true,
            |engine| engine.has_graph_in_execution(name),
            graph_store_error,
        )
    }

    pub(crate) fn graph_label_in_execution(
        &self,
        graph: &str,
        label: &str,
    ) -> StorageBackendResult<Option<(u32, uqa_graph::LabelKind)>> {
        let Some(handle) = self.graph_handle_in_execution(graph)? else {
            return Ok(None);
        };
        handle
            .graph_label_identity(graph, label)
            .map_err(graph_store_error)
    }

    pub(crate) fn has_graph_in_execution(&self, name: &str) -> StorageBackendResult<bool> {
        self.synchronize_catalog_registries()?;
        Ok(self.graph_handle_in_execution(name)?.is_some())
    }

    /// Every named graph with its `ag_label` entries, read under one catalog
    /// lock so catalog relations that mirror graphs do not re-read the
    /// registry once per graph.
    pub fn graph_label_catalog(
        &self,
    ) -> StorageBackendResult<Vec<(String, Vec<uqa_graph::GraphLabelInfo>)>> {
        self.with_graph_read_snapshot(|engine| {
            engine.observe_graph_definition(
                uqa_storage::catalog::graph_observations::GraphDefinitionKind::NamedGraph,
                None,
            )?;
            let context = engine.graph_read_context()?;
            engine
                .visible_graph_handles()?
                .iter()
                .map(|(name, store)| {
                    let labels = match (store.as_ref(), context.as_ref()) {
                        (uqa_graph::GraphStoreHandle::Persistent(store), Some(context)) => store
                            .with_serializable_read(context.clone(), &engine.runtime.cancellation)
                            .graph_labels(name),
                        _ => store.graph_labels(name),
                    };
                    labels
                        .map(|labels| (name.clone(), labels))
                        .map_err(graph_store_error)
                })
                .collect()
        })
    }

    /// The surviving `ag_label` entries of a named graph in label-id order.
    /// `None` when the graph does not exist.
    pub fn list_graph_labels(
        &self,
        graph: &str,
    ) -> StorageBackendResult<Option<Vec<uqa_graph::GraphLabelInfo>>> {
        self.with_direct_query_snapshot(
            true,
            |engine| engine.graph_labels_in_execution(graph),
            graph_store_error,
        )
    }

    pub(crate) fn graph_labels_in_execution(
        &self,
        graph: &str,
    ) -> StorageBackendResult<Option<Vec<uqa_graph::GraphLabelInfo>>> {
        self.synchronize_catalog_registries()?;
        let Some(store) = self.graph_handle_in_execution(graph)? else {
            return Ok(None);
        };
        store
            .graph_labels(graph)
            .map(Some)
            .map_err(graph_store_error)
    }

    /// Register an empty vertex or edge label in a named graph
    /// (`create_vlabel` / `create_elabel`). Returns `false` when a label of
    /// that name already exists in the graph and fails when the graph does
    /// not exist.
    pub fn create_graph_label(
        &self,
        graph: &str,
        label: &str,
        kind: uqa_graph::LabelKind,
    ) -> StorageBackendResult<bool> {
        self.with_implicit_graph_transaction(move |engine| {
            engine.create_graph_label_inner(graph, label, kind)
        })
    }

    fn create_graph_label_inner(
        &self,
        graph: &str,
        label: &str,
        kind: uqa_graph::LabelKind,
    ) -> StorageBackendResult<bool> {
        self.synchronize_catalog_registries()?;
        let Some(mut candidate) = self.graph_write_candidate(graph, false)? else {
            return Err(super::StorageBackendError::Other(format!(
                "graph `{graph}` does not exist"
            )));
        };
        let created = candidate
            .create_label(graph, label, kind)
            .map_err(graph_store_error)?
            .is_some();
        if !created {
            return Ok(false);
        }
        let published = self.publish_graph_candidate(candidate)?;
        self.durable.graphs.write().insert(graph, published)?;
        self.note_catalog_registry_changed();
        Ok(true)
    }

    /// Drop a label and every entity carrying it from a named graph
    /// (`drop_label`). Incident edge rows survive vertex-label removal like
    /// AGE's `DROP TABLE`. Returns `false` when the label is not registered
    /// and fails when the graph does not exist.
    pub fn drop_graph_label(&self, graph: &str, label: &str) -> StorageBackendResult<bool> {
        self.with_implicit_graph_transaction(move |engine| {
            engine.drop_graph_label_inner(graph, label)
        })
    }

    /// Stored views whose exact relation binding prevents a label relation from being dropped.
    pub(crate) fn graph_label_relation_dependents(
        &self,
        graph: &str,
        label: &str,
    ) -> StorageBackendResult<Vec<String>> {
        self.synchronize_catalog_registries()?;
        let relation_name = format!(
            "{}.{}",
            uqa_sql::expr::quote_ident(graph),
            uqa_sql::expr::quote_ident(label)
        );
        self.views_depending_on_relation(&relation_name)
    }

    fn drop_graph_label_inner(&self, graph: &str, label: &str) -> StorageBackendResult<bool> {
        let dependent_views = self.graph_label_relation_dependents(graph, label)?;
        if !dependent_views.is_empty() {
            return Err(super::StorageBackendError::Other(format!(
                "cannot drop label `{}.{}`: dependent view(s) `{}` still reference it",
                uqa_sql::expr::quote_ident(graph),
                uqa_sql::expr::quote_ident(label),
                dependent_views.join("`, `")
            )));
        }
        let Some(mut candidate) = self.graph_write_candidate(graph, false)? else {
            return Err(super::StorageBackendError::Other(format!(
                "graph `{graph}` does not exist"
            )));
        };
        let Some((label_id, _)) = candidate
            .drop_label(graph, label)
            .map_err(graph_store_error)?
        else {
            return Ok(false);
        };
        self.invalidate_graph_path_indexes(graph)?;
        let published = self.publish_graph_candidate(candidate)?;
        self.forget_graph_label_oids(graph, &[label_id])?;
        self.durable.graphs.write().insert(graph, published)?;
        self.note_catalog_registry_changed();
        Ok(true)
    }

    /// Rename a named graph (`alter_graph(..., 'RENAME', ...)`). Returns
    /// `false` when `from` does not exist and fails when `to` is already a
    /// graph.
    pub fn rename_graph(&self, from: &str, to: &str) -> StorageBackendResult<bool> {
        self.with_implicit_graph_transaction(move |engine| engine.rename_graph_inner(from, to))
    }

    fn rename_graph_inner(&self, from: &str, to: &str) -> StorageBackendResult<bool> {
        self.synchronize_catalog_registries()?;
        let Some(mut candidate) = self.graph_write_candidate(from, false)? else {
            return Ok(false);
        };
        if from == to {
            return Ok(true);
        }
        if self.has_graph_in_execution(to)? {
            return Err(super::StorageBackendError::Other(format!(
                "graph `{to}` already exists"
            )));
        }
        let labels = candidate.graph_labels(from).map_err(graph_store_error)?;
        candidate
            .rename_graph(from, to)
            .map_err(graph_store_error)?;
        let replacements = labels
            .into_iter()
            .map(|label| {
                (
                    RelationIdentity::new(from, &label.name),
                    RelationIdentity::new(to, label.name),
                )
            })
            .collect::<BTreeMap<_, _>>();
        self.rewrite_view_relation_references(&replacements)?;
        self.invalidate_graph_path_indexes(from)?;
        self.rename_graph_oids(from, to)?;
        let published = self.publish_graph_candidate(candidate)?;
        let mut graphs = self.durable.graphs.write();
        graphs.rename(from, to, published)?;
        drop(graphs);
        self.note_catalog_registry_changed();
        Ok(true)
    }

    /// Insert a vertex into a named graph, creating the graph if needed.
    pub fn add_graph_vertex(
        &self,
        vertex: uqa_core::Vertex,
        graph: &str,
    ) -> StorageBackendResult<()> {
        self.with_implicit_graph_transaction(move |engine| {
            engine.add_graph_vertex_inner(vertex, graph)
        })
    }

    fn add_graph_vertex_inner(
        &self,
        vertex: uqa_core::Vertex,
        graph: &str,
    ) -> StorageBackendResult<()> {
        self.mutate_graph(graph, true, |store| store.add_vertex(vertex, graph))
            .map(|_| ())
    }

    /// Insert an edge into a named graph, creating the graph if needed.
    pub fn add_graph_edge(&self, edge: uqa_core::Edge, graph: &str) -> StorageBackendResult<()> {
        self.with_implicit_graph_transaction(move |engine| engine.add_graph_edge_inner(edge, graph))
    }

    fn add_graph_edge_inner(&self, edge: uqa_core::Edge, graph: &str) -> StorageBackendResult<()> {
        self.mutate_graph(graph, true, |store| store.add_edge(edge, graph))
            .map(|_| ())
    }

    /// Apply a [`uqa_graph::GraphDelta`] to a named graph as one atomic batch
    /// of vertex and edge additions or removals.
    pub fn apply_graph_delta(
        &self,
        graph: &str,
        delta: &uqa_graph::GraphDelta,
    ) -> StorageBackendResult<()> {
        self.with_implicit_graph_transaction(|engine| engine.apply_graph_delta_inner(graph, delta))
    }

    fn apply_graph_delta_inner(
        &self,
        graph: &str,
        delta: &uqa_graph::GraphDelta,
    ) -> StorageBackendResult<()> {
        self.mutate_graph(graph, true, |store| {
            for op in delta.ops() {
                match op {
                    uqa_graph::DeltaOp::AddVertex(vertex) => {
                        store.add_vertex(vertex.clone(), graph)
                    }
                    uqa_graph::DeltaOp::RemoveVertex(id) => store.remove_vertex(*id, graph),
                    uqa_graph::DeltaOp::AddEdge(edge) => store.add_edge(edge.clone(), graph),
                    uqa_graph::DeltaOp::RemoveEdge(id) => store.remove_edge(*id, graph),
                }?;
            }
            Ok(())
        })
        .map(|_| ())
    }

    /// Build (or replace) a path index for `graph` keyed by `name`.
    /// `label_sequences` is the set of label sequences to materialize; each
    /// sequence becomes a hash-friendly direct lookup for RPQ.
    pub fn build_path_index(
        &self,
        name: &str,
        graph: &str,
        label_sequences: &[Vec<String>],
    ) -> StorageBackendResult<bool> {
        self.with_implicit_graph_transaction(|engine| {
            engine.build_path_index_inner(name, graph, label_sequences)
        })
    }

    fn build_path_index_inner(
        &self,
        name: &str,
        graph: &str,
        label_sequences: &[Vec<String>],
    ) -> StorageBackendResult<bool> {
        self.synchronize_catalog_registries()?;
        self.observe_graph_definition(
            uqa_storage::catalog::graph_observations::GraphDefinitionKind::NamedGraph,
            Some(graph),
        )?;
        let key = path_index::key(graph, name);
        let indexes = {
            let graphs = self.durable.graphs.read();
            let Some(store) = graphs.get(graph) else {
                return Ok(false);
            };
            let mut indexes = self.durable.path_indexes.read().clone();
            match (&self.storage.catalog, &self.storage.backend) {
                (Some(catalog), Some(backend)) => indexes.with_persistent_build(
                    std::sync::Arc::clone(catalog),
                    std::sync::Arc::clone(backend),
                    &key,
                    graph,
                    label_sequences,
                ),
                (None, None) => {
                    let index = uqa_graph::PathIndex::build(store.as_ref(), graph, label_sequences)
                        .map_err(graph_store_error)?;
                    indexes.insert(&key, index)?;
                    Ok(indexes)
                }
                _ => {
                    return Err(super::StorageBackendError::Other(
                        "path-index catalog and backend must share a storage session".into(),
                    ))
                }
            }
            .map_err(graph_store_error)?
        };
        *self.durable.path_indexes.write() = indexes;
        self.note_catalog_registry_changed();
        Ok(true)
    }

    /// Drop a path index by `(graph, name)`. Return `true` when one existed.
    pub fn drop_path_index(&self, name: &str, graph: &str) -> StorageBackendResult<bool> {
        self.with_implicit_graph_transaction(|engine| engine.drop_path_index_inner(name, graph))
    }

    fn drop_path_index_inner(&self, name: &str, graph: &str) -> StorageBackendResult<bool> {
        self.synchronize_catalog_registries()?;
        let key = path_index::key(graph, name);
        let mut indexes = self.durable.path_indexes.read().clone();
        let index = indexes.get(&key).cloned();
        let physical = index
            .as_ref()
            .and_then(uqa_graph::PathIndex::physical_key)
            .unwrap_or(&key);
        self.observe_graph_definition(
            uqa_storage::catalog::graph_observations::GraphDefinitionKind::PathIndex,
            Some(physical),
        )?;
        if index.is_none() {
            return Ok(false);
        }
        let removed = indexes.remove(&key)?;
        if let Some(catalog) = self.storage.catalog.as_ref() {
            catalog.drop_path_index(physical)?;
        }
        *self.durable.path_indexes.write() = indexes;
        if removed {
            self.note_catalog_registry_changed();
        }
        Ok(removed)
    }

    /// Look up a path index by `(graph, name)`. Return a clone so the caller
    /// is not tied to the engine's lock.
    pub fn get_path_index(
        &self,
        name: &str,
        graph: &str,
    ) -> StorageBackendResult<Option<uqa_graph::PathIndex>> {
        self.with_graph_read_snapshot(|engine| engine.path_index_in_execution(name, graph))
    }

    fn path_index_in_execution(
        &self,
        name: &str,
        graph: &str,
    ) -> StorageBackendResult<Option<uqa_graph::PathIndex>> {
        let key = path_index::key(graph, name);
        let index = self.query_catalog_snapshot.as_ref().map_or_else(
            || self.durable.path_indexes.read().get(&key).cloned(),
            |snapshot| snapshot.path_indexes.get(&key).cloned(),
        );
        let physical = index
            .as_ref()
            .and_then(uqa_graph::PathIndex::physical_key)
            .unwrap_or(&key);
        self.observe_graph_definition(
            uqa_storage::catalog::graph_observations::GraphDefinitionKind::PathIndex,
            Some(physical),
        )?;
        if self.query_catalog_snapshot.is_some()
            || self.session.state.read().graph_overlay.is_some()
        {
            return Ok(match index {
                Some(index) => self
                    .graph_handle_in_execution(graph)?
                    .map(|store| index.with_graph_read_view(store)),
                None => None,
            });
        }
        Ok(index)
    }

    /// Sorted, reversible path index keys. Unambiguous names retain `<graph>::<name>`.
    pub fn list_path_indexes(&self) -> StorageBackendResult<Vec<String>> {
        self.with_graph_read_snapshot(|engine| {
            engine.observe_graph_definition(
                uqa_storage::catalog::graph_observations::GraphDefinitionKind::PathIndex,
                None,
            )?;
            Ok(engine.query_catalog_snapshot.as_ref().map_or_else(
                || engine.durable.path_indexes.read().keys().cloned().collect(),
                |snapshot| snapshot.path_indexes.keys().cloned().collect(),
            ))
        })
    }

    /// Read-only borrow of a named graph for ad-hoc query construction
    /// outside the SQL function path. Returns `None` when the graph
    /// is unknown.
    pub fn graph_with<R>(
        &self,
        name: &str,
        f: impl FnOnce(&uqa_graph::GraphStoreHandle) -> R,
    ) -> StorageBackendResult<Option<R>> {
        self.graph_handle_with(name, |store| f(store.as_ref()))
    }

    pub(crate) fn graph_handle_with<R>(
        &self,
        name: &str,
        f: impl FnOnce(&std::sync::Arc<uqa_graph::GraphStoreHandle>) -> R,
    ) -> StorageBackendResult<Option<R>> {
        self.with_graph_read_snapshot(|engine| {
            Ok(engine.graph_handle_in_execution(name)?.as_ref().map(f))
        })
    }

    /// The enclosing query owns the statement gate and physical snapshot.
    /// Parallel operators share that snapshot instead of reacquiring the
    /// coordinator's thread-affine statement gate from a worker thread.
    pub(crate) fn graph_handle_in_execution(
        &self,
        name: &str,
    ) -> StorageBackendResult<Option<std::sync::Arc<uqa_graph::GraphStoreHandle>>> {
        self.observe_graph_definition(
            uqa_storage::catalog::graph_observations::GraphDefinitionKind::NamedGraph,
            Some(name),
        )?;
        self.selected_graph_handle(name)
    }

    pub(crate) fn graph_statistics_with<R>(
        &self,
        name: &str,
        f: impl FnOnce(&uqa_graph::GraphStoreHandle) -> R,
    ) -> StorageBackendResult<Option<R>> {
        self.with_graph_read_snapshot(|engine| {
            Ok(engine
                .selected_graph_handle(name)?
                .map(|store| f(&store.for_statistics())))
        })
    }

    fn observe_graph_definition(
        &self,
        kind: uqa_storage::catalog::graph_observations::GraphDefinitionKind,
        name: Option<&str>,
    ) -> StorageBackendResult<()> {
        if let Some(context) = self.graph_read_context()? {
            self.new_graph_store()?
                .with_serializable_read(context, &self.runtime.cancellation)
                .observe_definition(kind, name)
                .map_err(graph_store_error)?;
        }
        Ok(())
    }

    fn selected_graph_handle(
        &self,
        name: &str,
    ) -> StorageBackendResult<Option<std::sync::Arc<uqa_graph::GraphStoreHandle>>> {
        let store = if let Some(snapshot) = &self.query_catalog_snapshot {
            snapshot.graphs.get(name).cloned()
        } else if let Some(overlay) = &self.session.state.read().graph_overlay {
            overlay.names.contains(name).then(|| {
                std::sync::Arc::new(uqa_graph::GraphStoreHandle::Persistent(
                    overlay.store.as_ref().clone().in_graph(name),
                ))
            })
        } else {
            self.durable.graphs.read().get(name).cloned()
        };
        let Some(context) = self.graph_read_context()? else {
            return Ok(store);
        };
        Ok(store.map(|store| {
            std::sync::Arc::new(
                store
                    .as_ref()
                    .clone()
                    .with_serializable_read(context, &self.runtime.cancellation),
            )
        }))
    }

    pub(super) fn bind_graph_reader(
        &self,
        store: uqa_graph::GraphStoreHandle,
    ) -> StorageBackendResult<uqa_graph::GraphStoreHandle> {
        match self.graph_read_context()? {
            None => Ok(store),
            Some(context) => Ok(store.with_serializable_read(context, &self.runtime.cancellation)),
        }
    }

    pub(crate) fn graph_read_context(
        &self,
    ) -> StorageBackendResult<Option<uqa_storage::mvcc::SerializableReadContext>> {
        Ok(self
            .storage
            .backend
            .as_ref()
            .and_then(|backend| backend.serializable_session())
            .map(uqa_storage::mvcc::SerializableSession::serializable_read_context)
            .transpose()?
            .flatten())
    }

    pub(crate) fn with_graph_read_snapshot<R>(
        &self,
        f: impl FnOnce(&Self) -> StorageBackendResult<R>,
    ) -> StorageBackendResult<R> {
        self.with_direct_query_snapshot(
            true,
            |engine| {
                engine.synchronize_catalog_registries()?;
                f(engine)
            },
            graph_store_error,
        )
    }

    /// Mutable borrow of a named graph for vertex / edge insertion.
    pub fn graph_with_mut<R>(
        &self,
        name: &str,
        f: impl FnOnce(&mut uqa_graph::GraphStoreHandle) -> uqa_graph::GraphStoreResult<R>,
    ) -> StorageBackendResult<Option<R>> {
        self.with_implicit_graph_transaction(move |engine| engine.graph_with_mut_inner(name, f))
    }

    fn graph_with_mut_inner<R>(
        &self,
        name: &str,
        f: impl FnOnce(&mut uqa_graph::GraphStoreHandle) -> uqa_graph::GraphStoreResult<R>,
    ) -> StorageBackendResult<Option<R>> {
        self.mutate_graph(name, false, f)
    }

    fn mutate_graph<R>(
        &self,
        name: &str,
        create: bool,
        f: impl FnOnce(&mut uqa_graph::GraphStoreHandle) -> uqa_graph::GraphStoreResult<R>,
    ) -> StorageBackendResult<Option<R>> {
        self.synchronize_catalog_registries()?;
        let Some(mut candidate) = self.graph_write_candidate(name, create)? else {
            return Ok(None);
        };
        let result = candidate
            .transaction(|store| {
                if !store.has_graph(name)? {
                    store.create_graph(name)?;
                }
                let result = f(store)?;
                self.invalidate_graph_path_indexes(name)?;
                Ok(result)
            })
            .map_err(graph_store_error)?;
        let published = self.publish_graph_candidate(candidate)?;
        self.durable.graphs.write().insert(name, published)?;
        self.note_catalog_registry_changed();
        Ok(Some(result))
    }

    /// Run a Cypher query against a named graph and return the
    /// `(columns, rows)` projected by the query's `RETURN` clause (or
    /// empty vectors when the query has no `RETURN`).
    ///
    /// This wires the full `CREATE` / `MERGE` / `SET` / `DELETE` /
    /// `UNWIND` surface through to the selected storage backend. The named graph is
    /// auto-created on first use.
    pub fn run_cypher(
        &self,
        graph: &str,
        query: &str,
        params: BTreeMap<String, Value>,
    ) -> Result<(Vec<String>, Vec<uqa_graph::cypher::ResultRow>), uqa_graph::cypher::CypherError>
    {
        self.execute_cypher(graph, CypherRequest::Text { query, params })
    }

    pub(crate) fn execute_cypher(
        &self,
        graph: &str,
        request: CypherRequest<'_>,
    ) -> Result<(Vec<String>, Vec<uqa_graph::cypher::ResultRow>), uqa_graph::cypher::CypherError>
    {
        use uqa_graph::cypher::{CypherError, CypherExecutor};
        // Even a read query can create its named graph on first use.
        self.with_direct_query_snapshot(
            false,
            move |engine| {
                // A parse failure must abort the same transaction frame as an execution error.
                let parsed;
                let (query, params, cursor) = match request {
                    CypherRequest::Text { query, ref params } => {
                        parsed = uqa_graph::cypher::parse_cypher(query)?;
                        (&parsed, params, None)
                    }
                    CypherRequest::Parsed {
                        query,
                        params,
                        cursor,
                    } => (query, params, cursor),
                };
                let existed = engine
                    .has_graph_in_execution(graph)
                    .map_err(CypherError::from)?;
                let resources =
                    uqa_execution::query::relational::QueryExpressionFactory::production_resources(
                        engine,
                    )
                    .map_err(graph_store_error)?;
                let control = resources.control();
                if query.mutates_graph() || !existed {
                    return engine.with_implicit_mapped_transaction(
                        |engine| engine.run_cypher_inner(graph, query, params, cursor, &control),
                        |error| CypherError::from(graph_store_error(error)),
                    );
                }
                let store = engine
                    .graph_handle_in_execution(graph)
                    .map_err(CypherError::from)?
                    .ok_or_else(|| {
                        CypherError::Storage(format!("graph {graph:?} does not exist"))
                    })?;
                uqa_graph::cypher::validate_default_label_relations(store.as_ref(), graph, query)?;
                CypherExecutor::read(store.as_ref(), graph, params, query, &control)
            },
            |error| CypherError::from(graph_store_error(error)),
        )
    }

    fn run_cypher_inner(
        &self,
        graph: &str,
        query: &uqa_graph::cypher::CypherQuery,
        params: &BTreeMap<String, Value>,
        cursor: Option<&mut uqa_graph::cypher::WriteCursor>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(Vec<String>, Vec<uqa_graph::cypher::ResultRow>), uqa_graph::cypher::CypherError>
    {
        use uqa_graph::cypher::{CypherError, CypherWriter};
        self.synchronize_catalog_registries()
            .map_err(CypherError::from)?;
        let mut candidate = self
            .graph_write_candidate(graph, true)
            .map_err(CypherError::from)?
            .expect("create candidate");
        let result = candidate.transaction_mapped(
            |store| {
                if !store.has_graph(graph).map_err(CypherError::from)? {
                    store.create_graph(graph).map_err(CypherError::from)?;
                }
                let result = CypherWriter::execute_in_catalog(
                    store,
                    graph,
                    params,
                    query,
                    control,
                    cursor,
                    |name, label| {
                        Ok(self
                            .graph_label_in_execution(name, label)?
                            .map(|(id, _)| id))
                    },
                )?;
                self.invalidate_graph_path_indexes(graph)
                    .map_err(CypherError::from)?;
                Ok(result)
            },
            CypherError::from,
        )?;
        let published = self
            .publish_graph_candidate(candidate)
            .map_err(CypherError::from)?;
        self.durable
            .graphs
            .write()
            .insert(graph, published)
            .map_err(CypherError::from)?;
        self.note_catalog_registry_changed();
        Ok(result)
    }

    fn invalidate_graph_path_indexes(&self, graph: &str) -> StorageBackendResult<()> {
        let mut indexes = self.durable.path_indexes.read().clone();
        indexes.remove_graph(graph)?;
        if let Some(catalog) = &self.storage.catalog {
            catalog.drop_graph_path_indexes(graph)?;
        }
        *self.durable.path_indexes.write() = indexes;
        Ok(())
    }
}
