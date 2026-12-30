//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Immutable graph-resource membership and cached native image footprints.

use crate::GraphStoreHandle;
use std::sync::Arc;
use uqa_core::memory::{MemoryBudget, MemoryError, Produced, ProductionControl, RetainedMap};
use uqa_storage::{CatalogFacade, PersistentStorageBackend, StorageBackendResult};

mod capture;
mod input;
mod persistent;
pub use capture::CapturedGraphCatalog;
pub use persistent::GraphCatalogInput;

#[derive(Clone)]
pub struct GraphCatalog {
    graphs: RetainedMap<Produced<String>, Arc<GraphStoreHandle>>,
    non_memory: usize,
}

impl Default for GraphCatalog {
    fn default() -> Self {
        Self::new(&MemoryBudget::new(usize::MAX))
    }
}

impl GraphCatalog {
    pub fn new(memory: &MemoryBudget) -> Self {
        Self {
            graphs: RetainedMap::new(memory),
            non_memory: 0,
        }
    }

    pub fn len(&self) -> usize {
        self.graphs.len()
    }

    pub fn budget(&self) -> &MemoryBudget {
        self.graphs.budget()
    }
    pub fn is_empty(&self) -> bool {
        self.graphs.is_empty()
    }
    /// Test graph membership against original key bytes with a caller-controlled comparison window.
    pub async fn contains_key_from<C: uqa_core::memory::MapKeyInput<str, Produced<String>>>(
        &self,
        name: &str,
        input: &mut C,
    ) -> Result<bool, C::Error> {
        Ok(self.graphs.get_from(name, input).await?.is_some())
    }

    pub fn get(&self, name: &str) -> Option<&Arc<GraphStoreHandle>> {
        self.graphs.get(name)
    }
    pub fn contains_key(&self, name: &str) -> bool {
        self.get(name).is_some()
    }
    pub fn iter(&self) -> impl Iterator<Item = (&String, &Arc<GraphStoreHandle>)> {
        self.graphs.iter().map(|(name, graph)| (&**name, graph))
    }
    pub fn keys(&self) -> impl Iterator<Item = &String> {
        self.iter().map(|(name, _)| name)
    }

    pub fn values(&self) -> impl Iterator<Item = &Arc<GraphStoreHandle>> {
        self.iter().map(|(_, graph)| graph)
    }

    /// The next reservation of this memory graph, independent of its label definitions and entity data.
    pub fn next_sequence_position(
        &self,
        name: &str,
        sequence: crate::GraphSequence<'_>,
    ) -> Option<u64> {
        match self.get(name)?.as_ref() {
            GraphStoreHandle::Memory(store) => store.next_sequence_position(name, sequence),
            GraphStoreHandle::Persistent(_) => None,
        }
    }

    /// Prepare a successor for an original transaction or capture. Only the selected graph's sequence advances.
    pub fn with_sequence_position(
        &self,
        name: &str,
        sequence: crate::GraphSequence<'_>,
        next: u64,
    ) -> crate::GraphStoreResult<Option<Self>> {
        let Some(GraphStoreHandle::Memory(original)) = self.get(name).map(AsRef::as_ref) else {
            return Ok(None);
        };
        if original
            .next_sequence_position(name, sequence)
            .is_none_or(|current| next <= current)
        {
            return Ok(None);
        }
        let mut store = original.clone();
        store.set_next_sequence_position(name, sequence, next)?;
        let mut successor = self.clone();
        successor.insert(name, Arc::new(GraphStoreHandle::Memory(store)))?;
        Ok(Some(successor))
    }

    /// Admit the selected name and native path before publishing matching membership, image footprint and provider capability.
    pub fn insert(&mut self, name: &str, graph: Arc<GraphStoreHandle>) -> StorageBackendResult<()> {
        let cancellation = uqa_core::CancellationToken::new();
        let production = ProductionControl::new(self.graphs.budget(), &cancellation, &cancellation);
        let key = production.copy_text(name)?;
        let payload = key
            .capacity()
            .checked_add(if non_memory(&graph) {
                name.len()
            } else {
                graph.image_retained_bytes()?
            })
            .ok_or(MemoryError::SizeOverflow)?;
        let non_memory = self.non_memory - usize::from(self.get(name).is_some_and(non_memory))
            + usize::from(non_memory(&graph));
        let mut graphs = self.graphs.clone();
        let graph = if matches!(graph.as_ref(), GraphStoreHandle::Persistent(_)) {
            Arc::new(Arc::unwrap_or_clone(graph).in_graph(name))
        } else {
            graph
        };
        graphs.insert(key, graph, payload)?;
        self.publish(Self { graphs, non_memory });
        Ok(())
    }

    pub fn remove(&mut self, name: &str) -> StorageBackendResult<bool> {
        let previous = self.get(name).is_some_and(non_memory);
        let mut graphs = self.graphs.clone();
        let removed = graphs.remove(name)?;
        self.publish(Self {
            graphs,
            non_memory: self.non_memory - usize::from(previous),
        });
        Ok(removed)
    }

    /// A replacement name and removal become one generation, including when either admission fails.
    pub fn rename(
        &mut self,
        from: &str,
        to: &str,
        graph: Arc<GraphStoreHandle>,
    ) -> StorageBackendResult<()> {
        let mut candidate = self.clone();
        candidate.remove(from)?;
        candidate.insert(to, graph)?;
        self.publish(candidate);
        Ok(())
    }

    pub fn clear(&mut self) {
        self.publish(Self::new(self.graphs.budget()));
    }

    /// Bind one selected physical view to the supplied names without observing or hydrating entities.
    pub fn bind_names<'a>(
        &self,
        names: impl IntoIterator<Item = &'a str>,
        graph: &Arc<GraphStoreHandle>,
    ) -> StorageBackendResult<Self> {
        let mut candidate = Self::new(self.graphs.budget());
        for name in names {
            candidate.insert(name, Arc::clone(graph))?;
        }
        Ok(candidate)
    }

    pub fn rebind_persistent(
        &self,
        catalog: Arc<dyn CatalogFacade>,
        backend: Arc<dyn PersistentStorageBackend>,
    ) -> StorageBackendResult<Self> {
        self.bind_names(
            self.keys().map(String::as_str),
            &Arc::new(GraphStoreHandle::from_catalog(catalog, backend)),
        )
    }

    /// Validate persisted label metadata and reconcile only changed membership. An unchanged catalog retains its existing root and needs no native node admission; a failed successor remains private.
    pub fn restored(
        &self,
        catalog: &dyn CatalogFacade,
        mut create: impl FnMut() -> StorageBackendResult<GraphStoreHandle>,
    ) -> StorageBackendResult<Option<Self>> {
        let names = catalog
            .load_named_graphs()?
            .into_iter()
            .collect::<std::collections::BTreeSet<_>>();
        let mut candidate = self.clone();
        let mut changed = false;
        for name in self.keys().filter(|name| !names.contains(*name)) {
            changed |= candidate.remove(name)?;
        }
        for name in names {
            let graph = if let Some(graph) = self.get(&name) {
                Arc::clone(graph)
            } else {
                let graph = Arc::new(create()?);
                candidate.insert(&name, Arc::clone(&graph))?;
                changed = true;
                graph
            };
            graph.label_registry(&name).map_err(|error| {
                uqa_storage::StorageBackendError::backend("graph catalog", error)
            })?;
        }
        Ok(changed.then_some(candidate))
    }

    fn publish(&mut self, successor: Self) {
        drop(std::mem::replace(self, successor));
    }
}

fn non_memory(graph: &Arc<GraphStoreHandle>) -> bool {
    !matches!(graph.as_ref(), GraphStoreHandle::Memory(_))
}

impl std::ops::Index<&str> for GraphCatalog {
    type Output = Arc<GraphStoreHandle>;
    fn index(&self, name: &str) -> &Self::Output {
        self.get(name).expect("graph catalog key")
    }
}

#[cfg(test)]
mod tests;
