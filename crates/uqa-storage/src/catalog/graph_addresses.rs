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
enum Record {
    Displacement,
    Version,
}

/// Only displacement and version records are scanned by logical ID. The
/// inverse index follows its displacement through copy, rename and removal.
#[derive(Clone, Copy)]
enum AddressKey {
    Logical(Record),
    Physical,
}

use AddressKey::{Logical, Physical};

impl AddressKey {
    const fn direction(self) -> &'static str {
        match self {
            Logical(Record::Displacement) => "forward",
            Logical(Record::Version) => "version",
            Physical => "inverse",
        }
    }

    fn decode(self, id: u64, encoded: &str) -> StorageBackendResult<u64> {
        let value = encoded.parse::<u64>().map_err(|_| invalid())?;
        let valid = match self {
            Logical(Record::Displacement) => value > id,
            Logical(Record::Version) => value != 0,
            Physical => value < id,
        };
        valid.then_some(value).ok_or_else(invalid)
    }
}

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
    fn prefix(self, key: AddressKey) -> String {
        let direction = key.direction();
        format!(
            "graph_address_{direction}::{}::{}::{}::",
            self.kind.as_str(),
            self.graph.len(),
            self.graph
        )
    }
    fn key(self, key: AddressKey, id: u64) -> String {
        format!("{}{id:016x}", self.prefix(key))
    }
    fn lookup(self, key: AddressKey, id: u64) -> StorageBackendResult<Option<u64>> {
        self.catalog
            .get_metadata(&self.key(key, id))?
            .map(|value| key.decode(id, &value))
            .transpose()
    }
    pub fn logical(self, physical: u64) -> StorageBackendResult<u64> {
        Ok(self.lookup(Physical, physical)?.unwrap_or(physical))
    }
    pub fn physical(self, logical: u64) -> StorageBackendResult<Option<u64>> {
        self.lookup(Logical(Record::Displacement), logical)
    }
    pub fn insert(self, logical: u64, physical: u64) -> StorageBackendResult<()> {
        if logical == physical {
            return Ok(());
        }
        if physical < logical
            || self.lookup(Physical, physical)?.is_some()
            || self.physical(logical)?.is_some()
        {
            return Err(invalid());
        }
        self.catalog.set_metadata(
            &self.key(Logical(Record::Displacement), logical),
            &physical.to_string(),
        )?;
        self.catalog
            .set_metadata(&self.key(Physical, physical), &logical.to_string())
    }
    pub fn version(self, logical: u64) -> StorageBackendResult<Option<u64>> {
        self.lookup(Logical(Record::Version), logical)
    }

    pub fn set_version(
        self,
        logical: u64,
        version: Option<std::num::NonZeroU64>,
    ) -> StorageBackendResult<()> {
        let key = self.key(Logical(Record::Version), logical);
        if let Some(version) = version {
            self.catalog.set_metadata(&key, &version.to_string())
        } else {
            self.catalog.delete_metadata(&key)
        }
    }

    pub fn last_version(self) -> StorageBackendResult<u64> {
        let mut latest = 0;
        self.visit(Record::Version, |_, version| latest = latest.max(version))?;
        Ok(latest)
    }

    fn visit(self, record: Record, mut f: impl FnMut(u64, u64)) -> StorageBackendResult<()> {
        let address = Logical(record);
        let prefix = self.prefix(address);
        self.catalog
            .visit_metadata_with_prefix(&prefix, &mut |key, value| {
                let logical =
                    u64::from_str_radix(key.strip_prefix(&prefix).ok_or_else(invalid)?, 16)
                        .map_err(|_| invalid())?;
                f(logical, address.decode(logical, value)?);
                Ok(())
            })
    }

    /// A physical cursor beyond a page's last public ID plus this bound
    /// cannot contribute another result to that page.
    pub fn maximum_displacement(self) -> StorageBackendResult<u64> {
        let mut maximum = 0;
        self.visit(Record::Displacement, |logical, physical| {
            maximum = maximum.max(physical - logical);
        })?;
        Ok(maximum)
    }
    /// Catalog callbacks borrow the provider. Release that borrow before any
    /// mutation, retaining at most one page of numeric keys at a time.
    fn transfer(self, to: Option<GraphAddresses<'_>>, remove: bool) -> StorageBackendResult<()> {
        self.transfer_records(Record::Displacement, to, remove)?;
        self.transfer_records(Record::Version, to, remove)
    }
    fn transfer_records(
        self,
        record: Record,
        to: Option<GraphAddresses<'_>>,
        remove: bool,
    ) -> StorageBackendResult<()> {
        let mut after = None;
        loop {
            let mut page = BTreeMap::new();
            self.visit(record, |logical, physical| {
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
            for (logical, value) in page {
                match record {
                    Record::Displacement => {
                        if self.logical(value)? != logical {
                            return Err(invalid());
                        }
                        if let Some(destination) = to {
                            destination.insert(logical, value)?;
                        }
                        if remove {
                            self.catalog.delete_metadata(&self.key(Physical, value))?;
                        }
                    }
                    Record::Version => {
                        if let Some(destination) = to {
                            destination.set_version(logical, std::num::NonZeroU64::new(value))?;
                        }
                    }
                }
                if remove {
                    self.catalog
                        .delete_metadata(&self.key(Logical(record), logical))?;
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

#[cfg(test)]
mod tests;
