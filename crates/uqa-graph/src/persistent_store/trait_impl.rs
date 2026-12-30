//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Graph operations over indexed durable records and storage checkpoints.

use super::{
    BTreeMap, BTreeSet, Direction, Edge, GraphEntityFilter, GraphEntityKind, GraphLabelRegistry,
    GraphStore, GraphStoreError, GraphStoreResult, LabelKind, PersistentGraphStore, Vertex,
};

impl GraphStore for PersistentGraphStore {
    fn check_read(&self) -> GraphStoreResult<()> {
        self.check_bound_read()
    }

    fn vertex_id_page(
        &self,
        graph: &str,
        after: Option<u64>,
        limit: usize,
    ) -> GraphStoreResult<Vec<u64>> {
        self.require_graph(graph)?;
        let filter = GraphEntityFilter::new(GraphEntityKind::Vertex, Some(graph));
        self.observe_selection(filter, after)?;
        self.selected_ids(filter, after, limit)
    }
    fn edge_id_page(
        &self,
        graph: &str,
        after: Option<u64>,
        limit: usize,
    ) -> GraphStoreResult<Vec<u64>> {
        self.require_graph(graph)?;
        let filter = GraphEntityFilter::new(GraphEntityKind::Edge, Some(graph));
        self.observe_selection(filter, after)?;
        self.selected_ids(filter, after, limit)
    }
    fn transaction<T>(
        &mut self,
        operation: impl FnOnce(&mut Self) -> GraphStoreResult<T>,
    ) -> GraphStoreResult<T> {
        self.transaction_mapped(operation, std::convert::identity)
    }

    fn create_graph(&mut self, name: &str) -> GraphStoreResult<()> {
        self.transaction(|store| {
            if !store.has_graph(name)? {
                store.storage.create_graph(name)?;
                let registry = GraphLabelRegistry {
                    allocation_id: if store.storage.identifiers()?.is_some() {
                        uqa_storage::catalog::new_nonzero_catalog_identity("graph", "allocation")?
                    } else {
                        [0; 16]
                    },
                    ..GraphLabelRegistry::default()
                };
                store.save_registry(name, &registry)?;
            }
            Ok(())
        })
    }
    fn drop_graph(&mut self, name: &str) -> GraphStoreResult<()> {
        self.transaction(|store| {
            if !store.has_graph(name)? {
                return Ok(());
            }
            for kind in [GraphEntityKind::Edge, GraphEntityKind::Vertex] {
                store.for_each_selected_id(GraphEntityFilter::new(kind, Some(name)), |id| {
                    store.detach_entity(kind, id, name)
                })?;
            }
            store.transfer_addresses(name, None)?;
            store.storage.delete_graph(name)
        })
    }
    fn graph_names(&self) -> GraphStoreResult<Vec<String>> {
        self.observe_definition(
            uqa_storage::catalog::graph_observations::GraphDefinitionKind::NamedGraph,
            None,
        )?;
        self.storage.graph_names()
    }
    fn has_graph(&self, name: &str) -> GraphStoreResult<bool> {
        self.observe_definition(
            uqa_storage::catalog::graph_observations::GraphDefinitionKind::NamedGraph,
            Some(name),
        )?;
        self.storage.has_graph(name)
    }
    fn union_graphs(&mut self, g1: &str, g2: &str, target: &str) -> GraphStoreResult<()> {
        self.algebra(g1, Some(g2), target, |_| true, true)
    }
    fn intersect_graphs(&mut self, g1: &str, g2: &str, target: &str) -> GraphStoreResult<()> {
        self.algebra(g1, Some(g2), target, |common| common, false)
    }
    fn difference_graphs(&mut self, g1: &str, g2: &str, target: &str) -> GraphStoreResult<()> {
        self.algebra(g1, Some(g2), target, |common| !common, false)
    }
    fn copy_graph(&mut self, source: &str, target: &str) -> GraphStoreResult<()> {
        self.algebra(source, None, target, |_| true, false)
    }

    fn add_vertex(&mut self, vertex: Vertex, graph: &str) -> GraphStoreResult<()> {
        self.transaction(|store| {
            store.require_graph(graph)?;
            store.storage.guard_definition(Some(graph))?;
            let mut vertex = vertex;
            let logical = vertex.vertex_id;
            vertex.vertex_id = store.write_address(graph, GraphEntityKind::Vertex, logical)?;
            store.reserve_id(GraphEntityKind::Vertex, vertex.vertex_id)?;
            store.storage.save_vertex(&vertex)?;
            store
                .storage
                .attach(GraphEntityKind::Vertex, vertex.vertex_id, graph)?;
            for owner in store
                .storage
                .memberships(GraphEntityKind::Vertex, vertex.vertex_id)?
            {
                store.storage.guard_definition(Some(&owner))?;
                let mut registry = store.restored_registry(&owner)?;
                if registry.observe(&vertex.label, logical, LabelKind::Vertex) {
                    store.save_registry(&owner, &registry)?;
                }
                store.append_version(&owner, &registry, GraphEntityKind::Vertex, logical)?;
            }
            Ok(())
        })
    }
    fn add_edge(&mut self, edge: Edge, graph: &str) -> GraphStoreResult<()> {
        self.transaction(|store| {
            store.require_graph(graph)?;
            let mut edge = edge;
            let logical = edge.edge_id;
            edge.edge_id = store.write_address(graph, GraphEntityKind::Edge, logical)?;
            let (source, target) = (edge.source_id, edge.target_id);
            let missing = |owner: &str| {
                GraphStoreError::InvalidMutation(format!(
                "edge {logical} references endpoint outside graph {owner:?}: {source} -> {target}"
            ))
            };
            let endpoint = |id| {
                store
                    .relation_address(GraphEntityKind::Vertex, id)?
                    .ok_or_else(|| missing(graph))
            };
            edge.source_id = endpoint(source)?;
            edge.target_id = endpoint(target)?;
            let mut owners = store
                .storage
                .memberships(GraphEntityKind::Edge, edge.edge_id)?;
            if !owners.iter().any(|owner| owner == graph) {
                owners.push(graph.to_owned());
            }
            for owner in &owners {
                store.storage.guard_definition(Some(owner))?;
                for id in [edge.source_id, edge.target_id] {
                    if !store
                        .storage
                        .has_membership(GraphEntityKind::Vertex, id, owner)?
                    {
                        return Err(missing(owner));
                    }
                    if store.storage.vertex(id)?.is_none() {
                        return Err(GraphStoreError::CorruptGraph(format!(
                            "graph membership references missing vertex {id}"
                        )));
                    }
                }
            }
            store.reserve_id(GraphEntityKind::Edge, edge.edge_id)?;
            store.storage.save_edge(&edge)?;
            store
                .storage
                .attach(GraphEntityKind::Edge, edge.edge_id, graph)?;
            for owner in owners {
                let mut registry = store.restored_registry(&owner)?;
                if registry.observe(&edge.label, logical, LabelKind::Edge) {
                    store.save_registry(&owner, &registry)?;
                }
                store.append_version(&owner, &registry, GraphEntityKind::Edge, logical)?;
            }
            Ok(())
        })
    }
    fn remove_vertex(&mut self, vertex_id: u64, graph: &str) -> GraphStoreResult<()> {
        self.transaction(|store| {
            store.require_graph(graph)?;
            if store
                .member_address(GraphEntityKind::Vertex, vertex_id, graph)?
                .is_none()
            {
                return Ok(());
            }
            for outgoing in [true, false] {
                let mut filter = GraphEntityFilter::new(GraphEntityKind::Edge, Some(graph));
                if outgoing {
                    filter.source = Some(vertex_id);
                } else {
                    filter.target = Some(vertex_id);
                }
                store.for_each_selected_id(filter, |id| {
                    store.detach_entity(GraphEntityKind::Edge, id, graph)
                })?;
            }
            store.detach_entity(GraphEntityKind::Vertex, vertex_id, graph)
        })
    }
    fn remove_edge(&mut self, edge_id: u64, graph: &str) -> GraphStoreResult<()> {
        self.transaction(|store| {
            store.require_graph(graph)?;
            store.detach_entity(GraphEntityKind::Edge, edge_id, graph)
        })
    }

    fn neighbors(
        &self,
        vertex_id: u64,
        label: Option<&str>,
        direction: Direction,
        graph: &str,
    ) -> GraphStoreResult<Vec<u64>> {
        self.require_vertex_in_graph(vertex_id, graph)?;
        let mut neighbors = Vec::new();
        for outgoing in [true, false] {
            if (outgoing && direction == Direction::In)
                || (!outgoing && direction == Direction::Out)
            {
                continue;
            }
            let mut filter = GraphEntityFilter::new(GraphEntityKind::Edge, Some(graph));
            filter.label = label;
            if outgoing {
                filter.source = Some(vertex_id);
            } else {
                filter.target = Some(vertex_id);
            }
            self.for_each_selected_id(filter, |id| {
                let edge = self.require_edge(id, graph)?;
                neighbors.push(if outgoing {
                    edge.target_id
                } else {
                    edge.source_id
                });
                Ok(())
            })?;
        }
        if direction == Direction::Both {
            neighbors.sort_unstable();
            neighbors.dedup();
        }
        Ok(neighbors)
    }
    fn vertices_by_label(&self, label: &str, graph: &str) -> GraphStoreResult<Vec<Vertex>> {
        self.require_graph(graph)?;
        let mut filter = GraphEntityFilter::new(GraphEntityKind::Vertex, Some(graph));
        filter.label = Some(label);
        let mut result = Vec::new();
        self.for_each_selected_id(filter, |id| {
            self.observe_entity(GraphEntityKind::Vertex, id)?;
            result.push(self.require_vertex(id)?);
            Ok(())
        })?;
        Ok(result)
    }
    fn row_version(&self, graph: &str, kind: LabelKind, id: u64) -> GraphStoreResult<u64> {
        if self.relation.as_deref() == Some(graph) {
            if let Some(index) = self.graph_addresses(super::identifiers::entity_kind(kind)) {
                return Ok(index.version(id)?.unwrap_or_default());
            }
        }
        Ok(0)
    }
    fn vertex_ids_by_label(&self, label: &str, graph: &str) -> GraphStoreResult<Vec<u64>> {
        self.require_graph(graph)?;
        let mut filter = GraphEntityFilter::new(GraphEntityKind::Vertex, Some(graph));
        filter.label = Some(label);
        Ok(self.collect_ids(filter)?.into_iter().collect())
    }
    fn vertices_in_graph(&self, graph: &str) -> GraphStoreResult<Vec<Vertex>> {
        self.require_graph(graph)?;
        let mut result = Vec::new();
        self.for_each_selected_id(
            GraphEntityFilter::new(GraphEntityKind::Vertex, Some(graph)),
            |id| {
                self.observe_entity(GraphEntityKind::Vertex, id)?;
                result.push(self.require_vertex(id)?);
                Ok(())
            },
        )?;
        Ok(result)
    }
    fn edges_in_graph(&self, graph: &str) -> GraphStoreResult<Vec<Edge>> {
        self.require_graph(graph)?;
        let mut result = Vec::new();
        self.for_each_selected_id(
            GraphEntityFilter::new(GraphEntityKind::Edge, Some(graph)),
            |id| {
                self.observe_entity(GraphEntityKind::Edge, id)?;
                result.push(self.require_edge(id, graph)?);
                Ok(())
            },
        )?;
        Ok(result)
    }
    fn vertex_graphs(&self, id: u64) -> GraphStoreResult<BTreeSet<String>> {
        self.selected_memberships(GraphEntityKind::Vertex, id)
    }
    fn edges_by_label(&self, label: &str, graph: &str) -> GraphStoreResult<Vec<Edge>> {
        self.require_graph(graph)?;
        let mut filter = GraphEntityFilter::new(GraphEntityKind::Edge, Some(graph));
        filter.label = Some(label);
        let mut edges = Vec::new();
        self.for_each_selected_id(filter, |id| {
            self.observe_entity(GraphEntityKind::Edge, id)?;
            edges.push(self.require_edge(id, graph)?);
            Ok(())
        })?;
        Ok(edges)
    }

    fn edge_graphs(&self, id: u64) -> GraphStoreResult<BTreeSet<String>> {
        self.selected_memberships(GraphEntityKind::Edge, id)
    }
    fn out_edge_ids(&self, id: u64, graph: &str) -> GraphStoreResult<BTreeSet<u64>> {
        self.require_vertex_in_graph(id, graph)?;
        let mut filter = GraphEntityFilter::new(GraphEntityKind::Edge, Some(graph));
        filter.source = Some(id);
        let ids = self.collect_ids(filter)?;
        for id in &ids {
            self.require_edge(*id, graph)?;
        }
        Ok(ids)
    }
    fn in_edge_ids(&self, id: u64, graph: &str) -> GraphStoreResult<BTreeSet<u64>> {
        self.require_vertex_in_graph(id, graph)?;
        let mut filter = GraphEntityFilter::new(GraphEntityKind::Edge, Some(graph));
        filter.target = Some(id);
        let ids = self.collect_ids(filter)?;
        for id in &ids {
            self.require_edge(*id, graph)?;
        }
        Ok(ids)
    }
    fn edge_ids_by_label(&self, label: &str, graph: &str) -> GraphStoreResult<BTreeSet<u64>> {
        self.require_graph(graph)?;
        let mut filter = GraphEntityFilter::new(GraphEntityKind::Edge, Some(graph));
        filter.label = Some(label);
        let ids = self.collect_ids(filter)?;
        for id in &ids {
            self.require_edge(*id, graph)?;
        }
        Ok(ids)
    }
    fn vertex_ids_in_graph(&self, graph: &str) -> GraphStoreResult<BTreeSet<u64>> {
        self.require_graph(graph)?;
        self.collect_ids(GraphEntityFilter::new(GraphEntityKind::Vertex, Some(graph)))
    }
    fn require_vertex_in_graph(&self, id: u64, graph: &str) -> GraphStoreResult<()> {
        self.require_graph(graph)?;
        self.observe_membership(GraphEntityKind::Vertex, id, Some(graph))?;
        if self
            .member_address(GraphEntityKind::Vertex, id, graph)?
            .is_none()
        {
            return Err(GraphStoreError::InvalidQuery(format!(
                "vertex {id} is not a member of graph {graph:?}"
            )));
        }
        self.require_vertex(id)?;
        Ok(())
    }

    fn degree_distribution(&self, graph: &str) -> GraphStoreResult<BTreeMap<u64, u64>> {
        self.require_graph(graph)?;
        let mut result = BTreeMap::new();
        self.for_each_selected_id(
            GraphEntityFilter::new(GraphEntityKind::Vertex, Some(graph)),
            |id| {
                let mut filter = GraphEntityFilter::new(GraphEntityKind::Edge, Some(graph));
                filter.source = Some(id);
                self.observe_selection(filter, None)?;
                result.insert(id, self.storage.count(self.physical_filter(filter)?)?);
                Ok(())
            },
        )?;
        Ok(result)
    }
    fn label_degree(&self, label: &str, graph: &str) -> GraphStoreResult<f64> {
        self.require_graph(graph)?;
        let mut sources = BTreeSet::new();
        let mut count = 0_usize;
        let mut filter = GraphEntityFilter::new(GraphEntityKind::Edge, Some(graph));
        filter.label = Some(label);
        self.for_each_selected_id(filter, |id| {
            sources.insert(self.require_edge(id, graph)?.source_id);
            count += 1;
            Ok(())
        })?;
        if sources.is_empty() {
            return Ok(0.0);
        }
        Ok(
            crate::memory_store::usize_to_f64_exact(count, "edge label count")?
                / crate::memory_store::usize_to_f64_exact(
                    sources.len(),
                    "edge label source count",
                )?,
        )
    }
    fn vertex_label_counts(&self, graph: &str) -> GraphStoreResult<BTreeMap<String, u64>> {
        self.require_graph(graph)?;
        let mut result = BTreeMap::new();
        self.for_each_selected_id(
            GraphEntityFilter::new(GraphEntityKind::Vertex, Some(graph)),
            |id| {
                *result.entry(self.require_vertex(id)?.label).or_default() += 1;
                Ok(())
            },
        )?;
        Ok(result)
    }
    fn get_vertex(&self, id: u64) -> GraphStoreResult<Option<Vertex>> {
        self.observe_entity(GraphEntityKind::Vertex, id)?;
        self.selected_vertex(id)
    }
    fn for_each_vertex_borrowed(
        &self,
        ids: &[u64],
        visit: &mut dyn FnMut(u64, Option<&Vertex>) -> bool,
    ) -> GraphStoreResult<Option<usize>> {
        // Observation namespaces can themselves require storage reads. Keep
        // those per-entity admissions outside a borrowed physical read window.
        if self.read.is_some() || self.relation.is_some() {
            return Ok(None);
        }
        self.storage.for_each_vertex_borrowed(ids, visit)
    }
    fn get_edge(&self, id: u64) -> GraphStoreResult<Option<Edge>> {
        self.observe_entity(GraphEntityKind::Edge, id)?;
        self.selected_edge(id)
    }
    fn next_vertex_id(&mut self) -> GraphStoreResult<u64> {
        self.allocate_counter(GraphEntityKind::Vertex)
    }
    fn next_edge_id(&mut self) -> GraphStoreResult<u64> {
        self.allocate_counter(GraphEntityKind::Edge)
    }
    fn allocate_vertex_id(&mut self, label: &str, graph: &str) -> GraphStoreResult<u64> {
        self.allocate_label_entry(label, graph, LabelKind::Vertex, Ok)
    }
    fn allocate_edge_id(&mut self, label: &str, graph: &str) -> GraphStoreResult<u64> {
        self.allocate_label_entry(label, graph, LabelKind::Edge, Ok)
    }
    fn allocate_label_entry<E: From<crate::GraphStoreError> + std::fmt::Display>(
        &mut self,
        label: &str,
        graph: &str,
        kind: crate::LabelKind,
        resolve: impl FnOnce(u64) -> Result<u64, E>,
    ) -> Result<u64, E> {
        self.allocate_label_id(label, graph, kind, resolve)
    }
    fn clear(&mut self) -> GraphStoreResult<()> {
        self.transaction(|store| {
            if let Some(name) = store.relation.clone() {
                return store.drop_graph(&name);
            }
            for graph in store.graph_names()? {
                store.drop_graph(&graph)?;
            }
            for kind in [GraphEntityKind::Vertex, GraphEntityKind::Edge] {
                // Also release global records left without any membership.
                store.for_each_selected_id(
                    GraphEntityFilter::new(kind, None),
                    |id| match kind {
                        GraphEntityKind::Vertex => store.storage.delete_vertex(id),
                        GraphEntityKind::Edge => store.storage.delete_edge(id),
                    },
                )?;
                store.storage.save_counter(kind, 1)?;
            }
            store.storage.reset_identifiers()?;
            Ok(())
        })
    }
    fn vertices(&self) -> GraphStoreResult<BTreeMap<u64, Vertex>> {
        let mut result = BTreeMap::new();
        self.for_each_selected_id(
            GraphEntityFilter::new(GraphEntityKind::Vertex, None),
            |id| {
                self.observe_entity(GraphEntityKind::Vertex, id)?;
                result.insert(id, self.require_vertex(id)?);
                Ok(())
            },
        )?;
        Ok(result)
    }
    fn edges(&self) -> GraphStoreResult<BTreeMap<u64, Edge>> {
        let mut result = BTreeMap::new();
        self.for_each_selected_id(GraphEntityFilter::new(GraphEntityKind::Edge, None), |id| {
            self.observe_entity(GraphEntityKind::Edge, id)?;
            let edge = self
                .selected_edge(id)?
                .ok_or_else(|| GraphStoreError::CorruptGraph(format!("missing edge {id}")))?;
            result.insert(id, edge);
            Ok(())
        })?;
        Ok(result)
    }
}
