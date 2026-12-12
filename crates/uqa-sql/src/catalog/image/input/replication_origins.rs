//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Validate each durable origin as its definition arrives. Empty names are
//! valid text. Ordering and identity uniqueness still span the whole image.

use super::{continuation, invalid, Fields};
use crate::{
    catalog::replication_origins::{ReplicationOriginID, ReplicationOrigins},
    SQLError,
};
use uqa_core::{
    memory::{Budgeted, BudgetedMap, MemoryBudget},
    CancellationToken,
};

impl ReplicationOrigins {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for ReplicationOrigins {
    type Scratch = BudgetedMap<ReplicationOriginID, ()>;
    const MAGIC: [u8; 8] = super::super::REPLICATION_ORIGINS;

    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), BudgetedMap::new(memory))
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        claims: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let name = input.ordered_text(registry.last_durable_key()).await?;
        if !ReplicationOriginID::valid_name(&name) {
            return Err(invalid("replication origin name"));
        }
        let id = ReplicationOriginID::from_oid(input.catalog_oid().await?)
            .ok_or_else(|| invalid("replication origin ID"))?;
        if claims.insert(id, ())?.is_some() {
            return Err(invalid("duplicate replication origin ID"));
        }
        registry.insert_image_entry(
            name,
            Budgeted::new(id, input.binary.memory.empty_reservation()),
        )
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
