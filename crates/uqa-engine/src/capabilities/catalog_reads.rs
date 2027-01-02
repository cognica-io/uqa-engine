//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reuse the immutable definitions selected by this Engine session.

use super::{CatalogEpochs, CatalogReadView, QueryRuntime, SessionContext};
use std::sync::Arc;
use uqa_core::memory::MemoryBudget;
use uqa_execution::catalog::{
    CachedCatalogReadGeneration, CatalogReadRoot, CatalogReadSnapshot, GraphCatalogOverlay,
};
use uqa_sql::catalog::temporary_namespace::TemporaryNamespaceOids;

#[derive(Clone, PartialEq, Eq)]
pub(crate) struct DefinitionRevision {
    tables: u64,
    table_definitions: crate::state::TableCatalogRevision,
    registries: u64,
    definitions: u64,
    session: u64,
}

impl DefinitionRevision {
    pub(super) fn new(
        epochs: CatalogEpochs,
        table_definitions: crate::state::TableCatalogRevision,
        definitions: u64,
        session: u64,
    ) -> Self {
        Self {
            tables: epochs.table_catalog,
            table_definitions,
            registries: epochs.catalog_registry,
            definitions,
            session,
        }
    }
}

pub(super) struct CatalogEntry {
    revision: DefinitionRevision,
    generation: CachedCatalogReadGeneration,
    root: Option<CatalogReadRoot>,
}

#[derive(Default)]
pub(crate) struct CatalogViewCache {
    ordinary: Option<CatalogEntry>,
    charged: Option<CatalogEntry>,
}

impl CatalogViewCache {
    pub(super) fn get(
        &self,
        revision: &DefinitionRevision,
        budget: Option<&MemoryBudget>,
    ) -> (Option<CatalogReadView>, Option<CatalogReadRoot>) {
        let slot = if budget.is_some() {
            &self.charged
        } else {
            &self.ordinary
        };
        match slot {
            Some(entry) if &entry.revision == revision => {
                (entry.generation.read(budget), entry.root.clone())
            }
            _ => (None, None),
        }
    }

    pub(super) fn store(
        &mut self,
        revision: DefinitionRevision,
        view: &CatalogReadView,
        root: Option<CatalogReadRoot>,
        budget: Option<&MemoryBudget>,
    ) -> Option<CatalogEntry> {
        let slot = if budget.is_some() {
            &mut self.charged
        } else {
            &mut self.ordinary
        };
        slot.replace(CatalogEntry {
            revision,
            generation: view.cache_generation(),
            root,
        })
    }
}

impl QueryRuntime {
    pub(crate) fn invalidate_catalog_views(&self) {
        self.regtype_output_cache.clear();
        let retired = std::mem::take(&mut *self.catalog_views.lock());
        drop(retired);
    }
}

/// Graph overlays and the temporary namespace are selected from session state independently of durable definitions.
pub(super) struct SessionDefinitions {
    pub(super) overlay: Option<GraphCatalogOverlay>,
    temporary: Option<TemporaryNamespaceOids>,
}

impl SessionDefinitions {
    pub(super) fn current(session: &SessionContext, include_overlay: bool) -> Self {
        let (overlay, temporary) = {
            let state = session.state.read();
            let overlay = if include_overlay {
                state
                    .graph_overlay
                    .as_ref()
                    .map(|graph| GraphCatalogOverlay {
                        names: graph.names.clone(),
                        store: graph.store.clone(),
                    })
            } else {
                None
            };
            (overlay, state.temporary_namespace)
        };
        Self { overlay, temporary }
    }

    pub(super) fn matches(&self, selected: &CatalogReadSnapshot) -> bool {
        let same_graphs = match (&self.overlay, &selected.graph_overlay) {
            (Some(current), Some(captured)) => {
                Arc::ptr_eq(&current.store, &captured.store)
                    && Arc::ptr_eq(&current.names, &captured.names)
            }
            (None, None) => true,
            _ => false,
        };
        same_graphs
            && self.temporary
                == selected
                    .temporary_namespace
                    .as_ref()
                    .map(|namespace| namespace.oids)
    }
}
