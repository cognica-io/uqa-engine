//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Sparse per-graph exceptions to direct graphid addressing. Each reservation
//! writes two independent records. Concurrent allocations in the same label
//! therefore share neither a mutable directory nor a commit precondition.

use super::{CatalogFacade, MAX_GRAPH_ID_PAGE};
use crate::{GraphEntityKind, StorageBackendError, StorageBackendResult};
use std::collections::BTreeMap;

#[derive(Clone, Copy)]
pub struct GraphAddresses<'a> {
    catalog: &'a dyn CatalogFacade,
    graph: &'a str,
    kind: GraphEntityKind,
}

fn invalid() -> StorageBackendError {
    StorageBackendError::Other("inconsistent graph relation address".into())
}

impl<'a> GraphAddresses<'a> {
    pub fn new(catalog: &'a dyn CatalogFacade, graph: &'a str, kind: GraphEntityKind) -> Self {
        Self {
            catalog,
            graph,
            kind,
        }
    }

    // The byte count separates names containing the key separator.
    fn prefix(self, direction: &str) -> String {
        format!(
            "graph_address_{direction}::{}::{}::{}::",
            self.kind.as_str(),
            self.graph.len(),
            self.graph
        )
    }
    fn key(self, direction: &str, id: u64) -> String {
        format!("{}{id:016x}", self.prefix(direction))
    }
    fn lookup(self, direction: &str, id: u64) -> StorageBackendResult<Option<u64>> {
        self.catalog
            .get_metadata(&self.key(direction, id))?
            .map(|value| value.parse().map_err(|_| invalid()))
            .transpose()
    }
    pub fn logical(self, physical: u64) -> StorageBackendResult<u64> {
        Ok(self.lookup("inverse", physical)?.unwrap_or(physical))
    }
    pub fn physical(self, logical: u64) -> StorageBackendResult<Option<u64>> {
        self.lookup("forward", logical)
    }
    pub fn insert(self, logical: u64, physical: u64) -> StorageBackendResult<()> {
        if logical == physical {
            return Ok(());
        }
        if physical < logical
            || self.lookup("inverse", physical)?.is_some()
            || self.physical(logical)?.is_some()
        {
            return Err(invalid());
        }
        self.catalog
            .set_metadata(&self.key("forward", logical), &physical.to_string())?;
        self.catalog
            .set_metadata(&self.key("inverse", physical), &logical.to_string())
    }
    fn visit(self, mut f: impl FnMut(u64, u64)) -> StorageBackendResult<()> {
        let prefix = self.prefix("forward");
        self.catalog
            .visit_metadata_with_prefix(&prefix, &mut |key, value| {
                let logical =
                    u64::from_str_radix(key.strip_prefix(&prefix).ok_or_else(invalid)?, 16)
                        .map_err(|_| invalid())?;
                let physical = value.parse().map_err(|_| invalid())?;
                if physical <= logical {
                    return Err(invalid());
                }
                f(logical, physical);
                Ok(())
            })
    }

    /// A physical cursor beyond a page's last public ID plus this bound
    /// cannot contribute another result to that page.
    pub fn maximum_displacement(self) -> StorageBackendResult<u64> {
        let mut maximum = 0;
        self.visit(|logical, physical| maximum = maximum.max(physical - logical))?;
        Ok(maximum)
    }
    /// Catalog callbacks borrow the provider. Release that borrow before any
    /// mutation, retaining at most one page of numeric keys at a time.
    fn transfer(self, to: Option<GraphAddresses<'_>>, remove: bool) -> StorageBackendResult<()> {
        let mut after = None;
        loop {
            let mut page = BTreeMap::new();
            self.visit(|logical, physical| {
                if after.is_none_or(|last| logical > last) {
                    page.insert(logical, physical);
                    if page.len() > MAX_GRAPH_ID_PAGE {
                        page.pop_last();
                    }
                }
            })?;
            if page.is_empty() {
                return Ok(());
            }
            let last_page = page.len() < MAX_GRAPH_ID_PAGE;
            for (logical, physical) in page {
                if self.logical(physical)? != logical {
                    return Err(invalid());
                }
                if let Some(destination) = to {
                    destination.insert(logical, physical)?;
                }
                if remove {
                    self.catalog
                        .delete_metadata(&self.key("inverse", physical))?;
                    self.catalog
                        .delete_metadata(&self.key("forward", logical))?;
                }
                after = Some(logical);
            }
            if last_page {
                return Ok(());
            }
        }
    }
    pub fn remove_or_rename(self, to: Option<&str>) -> StorageBackendResult<()> {
        self.transfer(
            to.map(|name| GraphAddresses::new(self.catalog, name, self.kind)),
            true,
        )
    }
    pub fn copy_to(self, target: &dyn CatalogFacade) -> StorageBackendResult<()> {
        self.transfer(
            Some(GraphAddresses::new(target, self.graph, self.kind)),
            false,
        )
    }
}
