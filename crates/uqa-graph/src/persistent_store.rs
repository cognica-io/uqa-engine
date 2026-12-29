//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Direct, indexed graph execution over durable records. Handles contain no
//! vertex, edge, membership, or adjacency replicas.

mod addresses;
mod catalog;
mod identifiers;
mod observations;
mod overlay;
pub mod storage;
mod trait_impl;

use std::collections::{BTreeMap, BTreeSet};
use std::sync::Arc;

use uqa_core::{Edge, Vertex};
use uqa_storage::{CatalogFacade, GraphEntityFilter, GraphEntityKind, PersistentStorageBackend};

use crate::{
    graphid_label_id, make_graphid, Direction, GraphLabelInfo, GraphLabelRegistry, GraphStore,
    GraphStoreError, GraphStoreResult, LabelKind,
};
use storage::GraphStorage;

const ID_PAGE_SIZE: usize = 256;

/// A session-bound durable graph handle. Cloning duplicates only the handle;
/// atomic rollback is provided by `GraphStore::transaction`, not by Clone.
pub struct PersistentGraphStore {
    storage: Arc<dyn GraphStorage>,
    relation: Option<Arc<str>>,
    resource: Option<Arc<dyn Send + Sync>>,
    read: Option<observations::GraphRead>,
    pub(crate) image_memory: Option<uqa_core::memory::MemoryReservation>,
}

impl Clone for PersistentGraphStore {
    fn clone(&self) -> Self {
        Self {
            storage: Arc::clone(&self.storage),
            relation: self.relation.clone(),
            resource: self.resource.clone(),
            read: self.read.clone(),
            image_memory: None,
        }
    }
}

impl std::fmt::Debug for PersistentGraphStore {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.debug_struct("PersistentGraphStore")
            .finish_non_exhaustive()
    }
}

impl PersistentGraphStore {
    /// The catalog and backend must belong to the same storage session.
    #[must_use]
    pub fn from_catalog(
        catalog: Arc<dyn CatalogFacade>,
        backend: Arc<dyn PersistentStorageBackend>,
    ) -> Self {
        Self::from_storage(Arc::new(catalog::CatalogGraphStorage {
            catalog,
            backend,
            _memory: None,
        }))
    }

    /// Select the label relation namespace for graph-local graphids.
    /// Physical graph handles remain usable independently of the SQL catalog.
    pub fn in_graph(mut self, name: &str) -> Self {
        if self.relation.as_deref() != Some(name) {
            self.relation = Some(Arc::from(name));
        }
        self
    }

    pub(crate) fn catalog_image_handle(
        name: &str,
        catalog: Arc<dyn CatalogFacade>,
        backend: Arc<dyn PersistentStorageBackend>,
        control: &uqa_storage::read_control::StorageReadControl,
    ) -> uqa_storage::StorageBackendResult<Arc<crate::GraphStoreHandle>> {
        control.check()?;
        let memory = control
            .memory()
            .reserve(size_of::<catalog::CatalogGraphStorage>())?;
        let mut store = Self::from_storage(Arc::new(catalog::CatalogGraphStorage {
            catalog,
            backend,
            _memory: Some(memory),
        }));
        store.image_memory = Some(
            control
                .memory()
                .reserve(size_of::<crate::GraphStoreHandle>().saturating_add(name.len()))?,
        );
        Ok(Arc::new(crate::GraphStoreHandle::Persistent(
            store.in_graph(name),
        )))
    }

    pub fn from_storage(storage: Arc<dyn GraphStorage>) -> Self {
        Self {
            storage,
            relation: None,
            resource: None,
            read: None,
            image_memory: None,
        }
    }

    /// Keep a physical snapshot's resource owner alive with every cloned
    /// handle (for example an encrypted temporary snapshot directory).
    pub fn retain_resource(mut self, resource: Arc<dyn Send + Sync>) -> Self {
        self.resource = Some(resource);
        self
    }

    /// Read from a pinned durable snapshot, with this transaction's writes
    /// overlaid by identity. No snapshot entities are copied into memory.
    pub fn with_read_snapshot(&self, snapshot: &Self) -> Self {
        let mut store = Self::from_storage(Arc::new(overlay::OverlayGraphStorage::new(
            self.clone(),
            snapshot.clone(),
        )));
        store.relation.clone_from(&snapshot.relation);
        store.read.clone_from(&snapshot.read);
        store
    }

    /// A mutation candidate copies only its changed-id sets. Previously
    /// published candidates are immutable rollback/savepoint checkpoints.
    pub fn fork_for_mutation(&self) -> Self {
        Self {
            storage: self
                .storage
                .fork_overlay()
                .unwrap_or_else(|| Arc::clone(&self.storage)),
            relation: self.relation.clone(),
            resource: self.resource.clone(),
            read: self.read.clone(),
            image_memory: None,
        }
    }

    /// Reuse a transaction's original pinned reader when it has no graph
    /// changes. A cursor can retain this owner independently of COMMIT.
    pub fn unmodified_read_snapshot(&self) -> Option<Self> {
        self.storage.unmodified_read_snapshot().map(|mut snapshot| {
            snapshot.relation.clone_from(&self.relation);
            if self.read.is_some() {
                snapshot.read.clone_from(&self.read);
            }
            snapshot
        })
    }

    pub(crate) fn transaction_mapped<T, E>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> Result<T, E>,
        map_error: impl Fn(GraphStoreError) -> E,
    ) -> Result<T, E>
    where
        E: std::fmt::Display,
    {
        let mut checkpoint = self.storage.begin_write().map_err(&map_error)?;
        let mut backup = self.clone();
        backup.image_memory = self.image_memory.take();
        let outcome =
            std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| match operation(self) {
                Ok(value) => match checkpoint.commit() {
                    Ok(()) => Ok(value),
                    Err(error) => {
                        checkpoint.rollback().map_err(|rollback| {
                            map_error(GraphStoreError::Storage(format!(
                                "{error}; rollback failed: {rollback}"
                            )))
                        })?;
                        Err(map_error(error))
                    }
                },
                Err(error) => {
                    checkpoint.rollback().map_err(|rollback| {
                        map_error(GraphStoreError::Storage(format!(
                            "{error}; rollback failed: {rollback}"
                        )))
                    })?;
                    Err(error)
                }
            }));
        drop(checkpoint);
        if matches!(&outcome, Ok(Ok(_))) {
            self.image_memory = backup.image_memory.take();
        } else {
            *self = backup;
        }
        match outcome {
            Ok(result) => result,
            Err(panic) => std::panic::resume_unwind(panic),
        }
    }

    fn require_graph(&self, graph: &str) -> GraphStoreResult<()> {
        if self.storage.has_graph(graph)? {
            Ok(())
        } else {
            Err(GraphStoreError::UnknownGraph(graph.to_owned()))
        }
    }

    fn for_each_id(
        &self,
        filter: GraphEntityFilter<'_>,
        mut visit: impl FnMut(u64) -> GraphStoreResult<()>,
    ) -> GraphStoreResult<()> {
        let mut after = None;
        loop {
            let ids = self.selected_ids(filter, after, ID_PAGE_SIZE)?;
            if ids.is_empty() {
                return Ok(());
            }
            after = ids.last().copied();
            for id in ids {
                visit(id)?;
            }
        }
    }

    fn collect_ids(&self, filter: GraphEntityFilter<'_>) -> GraphStoreResult<BTreeSet<u64>> {
        self.observe_selection(filter, None)?;
        let mut ids = BTreeSet::new();
        self.for_each_id(filter, |id| {
            ids.insert(id);
            Ok(())
        })?;
        Ok(ids)
    }

    fn require_vertex(&self, id: u64) -> GraphStoreResult<Vertex> {
        self.selected_vertex(id)?.ok_or_else(|| {
            GraphStoreError::CorruptGraph(format!(
                "graph membership references missing vertex {id}"
            ))
        })
    }

    fn require_edge(&self, id: u64, graph: &str) -> GraphStoreResult<Edge> {
        let edge = self.selected_edge(id)?.ok_or_else(|| {
            GraphStoreError::CorruptGraph(format!("graph {graph:?} references missing edge {id}"))
        })?;
        for endpoint in [edge.source_id, edge.target_id] {
            let physical = self.physical_id(GraphEntityKind::Vertex, endpoint)?;
            if self
                .storage
                .has_membership(GraphEntityKind::Vertex, physical, graph)?
            {
                if self.storage.vertex(physical)?.is_some() {
                    continue;
                }
            } else if self
                .storage
                .registry(graph)?
                .dropped_label_ids
                .contains(&graphid_label_id(endpoint))
            {
                continue;
            }
            return Err(GraphStoreError::CorruptGraph(format!(
                "graph {graph:?} edge {id} references missing endpoint {endpoint}"
            )));
        }
        Ok(edge)
    }

    fn detach_entity(&self, kind: GraphEntityKind, id: u64, graph: &str) -> GraphStoreResult<()> {
        let logical = id;
        let Some(id) = self.member_address(kind, logical, graph)? else {
            return Ok(());
        };
        if self.relation.as_deref() == Some(graph) && self.graph_addresses(kind).is_some() {
            self.storage
                .update_addresses(graph, kind, &mut |index| index.set_version(logical, None))?;
        }
        self.storage.detach(kind, id, graph)?;
        if self.storage.memberships(kind, id)?.is_empty() {
            match kind {
                GraphEntityKind::Vertex => self.storage.delete_vertex(id)?,
                GraphEntityKind::Edge => self.storage.delete_edge(id)?,
            }
        }
        Ok(())
    }

    fn reserve_id(&self, kind: GraphEntityKind, id: u64) -> GraphStoreResult<()> {
        if let Some(identifiers) = self.storage.identifiers()? {
            return self.observe_durable_id(&identifiers, kind, id);
        }
        let next = id.saturating_add(1);
        let previous = self.next_counter(kind)?;
        if next > previous || self.storage.counter(kind)?.is_none() {
            self.storage.save_counter(kind, next.max(previous))?;
        }
        Ok(())
    }

    fn next_counter(&self, kind: GraphEntityKind) -> GraphStoreResult<u64> {
        if let Some(next) = self.storage.counter(kind)? {
            return Ok(next);
        }
        Ok(self.storage.max_id(kind)?.unwrap_or(0).saturating_add(1))
    }

    fn allocate_counter(&mut self, kind: GraphEntityKind) -> GraphStoreResult<u64> {
        self.transaction(|store| {
            store.storage.guard_definition(None)?;
            if let Some(identifiers) = store.storage.identifiers()? {
                return store.allocate_durable_counter(&identifiers, kind);
            }
            let id = store.next_counter(kind)?;
            let next = id.checked_add(1).ok_or_else(|| {
                GraphStoreError::IdExhausted(format!("{} id counter overflow", kind.as_str()))
            })?;
            store.storage.save_counter(kind, next)?;
            Ok(id)
        })
    }

    fn allocate_label_id<E: From<GraphStoreError> + std::fmt::Display>(
        &mut self,
        label: &str,
        graph: &str,
        kind: LabelKind,
        resolve: impl FnOnce(u64) -> Result<u64, E>,
    ) -> Result<u64, E> {
        self.transaction_mapped(
            |store| {
                store.require_graph(graph)?;
                store.storage.guard_definition(Some(graph))?;
                let mut registry = store.restored_registry(graph)?;
                let selected = if label.is_empty() {
                    kind.default_label_name()
                } else {
                    label
                };
                store.observe_labels(graph, Some(selected))?;
                if registry.label_kind(selected).is_none() {
                    store.observe_labels(graph, Some(kind.default_label_name()))?;
                }
                let label_id = store.resolve_label(&mut registry, label, kind)?;
                if let Some(identifiers) = store.storage.identifiers()? {
                    let id = store.allocate_durable_label(
                        &identifiers,
                        &registry,
                        graph,
                        label_id,
                        kind,
                        resolve,
                    )?;
                    store.save_registry(graph, &registry)?;
                    return Ok(id);
                }
                let id = make_graphid(label_id, registry.next_sequence(label_id)?)?;
                store.save_registry(graph, &registry)?;
                resolve(id)
            },
            E::from,
        )
    }

    pub fn label_registry(&self, graph: &str) -> GraphStoreResult<GraphLabelRegistry> {
        self.observe_definition(
            uqa_storage::catalog::graph_observations::GraphDefinitionKind::NamedGraph,
            Some(graph),
        )?;
        self.observe_definition(
            uqa_storage::catalog::graph_observations::GraphDefinitionKind::LabelRegistry,
            Some(graph),
        )?;
        self.restored_registry(graph)
    }

    pub(crate) fn restored_registry(&self, graph: &str) -> GraphStoreResult<GraphLabelRegistry> {
        self.require_graph(graph)?;
        let mut registry = self.storage.registry(graph)?;
        if let Some(identifiers) = self.storage.identifiers()? {
            identifiers.restore_registry(graph, &mut registry)?;
        }
        Ok(registry)
    }

    pub fn graph_labels(&self, graph: &str) -> GraphStoreResult<Vec<GraphLabelInfo>> {
        self.observe_labels(graph, None)?;
        Ok(self.restored_registry(graph)?.labels())
    }

    pub fn graph_label_kind(
        &self,
        graph: &str,
        label: &str,
    ) -> GraphStoreResult<Option<LabelKind>> {
        Ok(self
            .graph_label_identity(graph, label)?
            .map(|(_, kind)| kind))
    }

    /// The registered id and kind, observing only the selected label definition.
    pub fn graph_label_identity(
        &self,
        graph: &str,
        label: &str,
    ) -> GraphStoreResult<Option<(u32, LabelKind)>> {
        self.observe_labels(graph, Some(label))?;
        Ok(self.restored_registry(graph)?.label_identity(label))
    }

    pub fn import_label_registry(
        &mut self,
        graph: &str,
        registry: &GraphLabelRegistry,
    ) -> GraphStoreResult<()> {
        self.transaction(|store| {
            let mut combined = store.label_registry(graph)?;
            combined.merge(registry);
            store.save_registry(graph, &combined)
        })
    }

    /// One-time legacy migration, streaming entity observations without
    /// retaining their properties or an entity map in the engine.
    pub fn rebuild_label_registry_from_ids(&mut self, graph: &str) -> GraphStoreResult<()> {
        self.transaction(|store| {
            let mut registry = store.restored_registry(graph)?;
            for kind in [GraphEntityKind::Vertex, GraphEntityKind::Edge] {
                store.for_each_id(GraphEntityFilter::new(kind, Some(graph)), |id| {
                    match kind {
                        GraphEntityKind::Vertex => registry.observe(
                            &store.require_vertex(id)?.label,
                            id,
                            LabelKind::Vertex,
                        ),
                        GraphEntityKind::Edge => registry.observe(
                            &store.require_edge(id, graph)?.label,
                            id,
                            LabelKind::Edge,
                        ),
                    };
                    Ok(())
                })?;
            }
            store.save_registry(graph, &registry)
        })
    }

    pub fn create_label(
        &mut self,
        graph: &str,
        label: &str,
        kind: LabelKind,
    ) -> GraphStoreResult<Option<u32>> {
        self.transaction(|store| {
            store.observe_labels(graph, Some(label))?;
            let mut registry = store.restored_registry(graph)?;
            if registry.label_kind(label).is_none() {
                store.observe_labels(graph, Some(kind.default_label_name()))?;
            }
            let result = registry.register_label_with(
                label,
                kind,
                store.label_reservation(registry.allocation_id)?,
            )?;
            if result.is_some() {
                store.save_registry(graph, &registry)?;
            }
            Ok(result)
        })
    }

    pub fn drop_label(
        &mut self,
        graph: &str,
        label: &str,
    ) -> GraphStoreResult<Option<(u32, LabelKind)>> {
        self.transaction(|store| {
            store.observe_labels(graph, Some(label))?;
            let mut registry = store.restored_registry(graph)?;
            let Some(kind) = registry.label_kind(label) else {
                return Ok(None);
            };
            let default = label == kind.default_label_name();
            let id = if default {
                store.observe_labels(graph, None)?;
                if let Some(dependent) = registry
                    .labels
                    .keys()
                    .find(|name| registry.label_kind(name) == Some(kind))
                {
                    return Err(GraphStoreError::InvalidMutation(format!(
                        "cannot drop default label {label} while label {dependent} depends on it"
                    )));
                }
                kind.default_label_id()
            } else {
                *registry.labels.get(label).ok_or_else(|| {
                    GraphStoreError::CorruptGraph(format!(
                        "graph {graph:?} label {label:?} has no registry id"
                    ))
                })?
            };
            let entity_kind = match kind {
                LabelKind::Vertex => GraphEntityKind::Vertex,
                LabelKind::Edge => GraphEntityKind::Edge,
            };
            let mut filter = GraphEntityFilter::new(entity_kind, Some(graph));
            if !default {
                filter.label = Some(label);
            }
            // AGE label removal intentionally preserves incident edge rows;
            // the tombstone distinguishes these from corrupt endpoints.
            store.for_each_selected_id(filter, |entity_id| {
                if !default || graphid_label_id(entity_id) == id {
                    store.detach_entity(entity_kind, entity_id, graph)?;
                }
                Ok(())
            })?;
            registry.remove_label(label);
            store.save_registry(graph, &registry)?;
            Ok(Some((id, kind)))
        })
    }

    pub fn rename_graph(&mut self, from: &str, to: &str) -> GraphStoreResult<()> {
        if from == to {
            return Ok(());
        }
        self.transaction(|store| {
            store.require_graph(from)?;
            if store.storage.has_graph(to)? {
                return Err(GraphStoreError::InvalidMutation(format!(
                    "graph {to:?} already exists"
                )));
            }
            store.storage.create_graph(to)?;
            let mut registry = store.label_registry(from)?;
            registry.capture_defaults(from);
            store.save_registry(to, &registry)?;
            for kind in [GraphEntityKind::Vertex, GraphEntityKind::Edge] {
                store.for_each_selected_id(GraphEntityFilter::new(kind, Some(from)), |id| {
                    let id = store.physical_id(kind, id)?;
                    store.storage.attach(kind, id, to)?;
                    store.storage.detach(kind, id, from)
                })?;
            }
            store.transfer_addresses(from, Some(to))?;
            store.storage.delete_graph(from)
        })
    }

    fn algebra(
        &mut self,
        first: &str,
        second: Option<&str>,
        target: &str,
        keep: impl Fn(bool) -> bool,
        include_second: bool,
    ) -> GraphStoreResult<()> {
        self.transaction(|store| {
            store.require_graph(first)?;
            if let Some(second) = second {
                store.require_graph(second)?;
            }
            store.create_graph(target)?;
            for kind in [GraphEntityKind::Vertex, GraphEntityKind::Edge] {
                store.for_each_selected_id(GraphEntityFilter::new(kind, Some(first)), |id| {
                    let common = match second {
                        Some(second) => {
                            store.observe_membership(kind, id, Some(second))?;
                            store.storage.has_membership(kind, id, second)?
                        }
                        None => false,
                    };
                    if keep(common) {
                        store.storage.attach(kind, id, target)?;
                    }
                    Ok(())
                })?;
                if let Some(second) = second.filter(|_| include_second) {
                    store
                        .for_each_selected_id(GraphEntityFilter::new(kind, Some(second)), |id| {
                            store.storage.attach(kind, id, target)
                        })?;
                }
            }
            let mut registry = store.label_registry(target)?;
            registry.merge(&store.label_registry(first)?);
            if let Some(second) = second {
                registry.merge(&store.label_registry(second)?);
            }
            store.save_registry(target, &registry)
        })
    }
}
