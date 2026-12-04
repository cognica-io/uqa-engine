//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read the large object directory from an ordered stream of object identities and bound ACLs.

use super::{continuation, invalid, Fields};
use crate::{
    catalog::security::large_objects::{LargeObjectMetadata, LargeObjects},
    SQLError,
};
use std::io::Read;
use uqa_core::{
    memory::{Budgeted, MemoryBudget},
    CancellationToken,
};

pub(in super::super) fn large_objects(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<LargeObjects, SQLError> {
    continuation::read_registry(reader, memory, cancellation)
}

impl LargeObjects {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry::<Self>(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for LargeObjects {
    type Scratch = ();
    const MAGIC: [u8; 8] = super::super::LARGE_OBJECTS;

    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), ())
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        (): &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let oid = input.catalog_oid().await?;
        if registry
            .last_durable_key()
            .is_some_and(|prior| *prior >= oid)
        {
            return Err(invalid("large object OID order"));
        }
        let owner = input.identity().await?;
        let (acl, acl_memory) = input.acl().await?.into_parts();
        registry.insert_image_entry(
            Budgeted::new(oid, input.binary.memory.empty_reservation()),
            Budgeted::new(LargeObjectMetadata { owner, acl }, acl_memory),
        )
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
