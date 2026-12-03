//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordinary and retained schema restoration share identity uniqueness and error order.

use uqa_core::{
    catalog_schema::SchemaTupleIdentity,
    memory::{ProductionControl, ProductionMap},
};
use uqa_storage::{StorageBackendError, StorageBackendResult};

pub(super) struct Identities<'a> {
    oids: ProductionMap<'a, i64, ()>,
    locations: ProductionMap<'a, uqa_core::TupleLocation, ()>,
    objects: ProductionMap<'a, [u8; 16], ()>,
}

impl<'a> Identities<'a> {
    pub(super) fn new(control: ProductionControl<'a>) -> Self {
        Self {
            oids: ProductionMap::new(control),
            locations: ProductionMap::new(control),
            objects: ProductionMap::new(control),
        }
    }

    pub(super) fn check(
        &mut self,
        name: &str,
        tuple: SchemaTupleIdentity,
    ) -> StorageBackendResult<()> {
        if self.oids.insert_copy(tuple.oid, ())?.is_some()
            || self.objects.insert_copy(tuple.object_id, ())?.is_some()
        {
            return Err(StorageBackendError::Other(format!(
                "duplicate schema catalog identity for `{name}`"
            )));
        }
        if let Some(location) = tuple.location {
            super::validate_bootstrap_slot(name, tuple, location)
                .map_err(StorageBackendError::Other)?;
            self.record_location(name, location)?;
        }
        Ok(())
    }

    pub(super) fn record_location(
        &mut self,
        name: &str,
        location: uqa_core::TupleLocation,
    ) -> StorageBackendResult<()> {
        if self.locations.insert_copy(location, ())?.is_some() {
            return Err(StorageBackendError::Other(format!(
                "duplicate schema tuple location for `{name}`"
            )));
        }
        Ok(())
    }
}
