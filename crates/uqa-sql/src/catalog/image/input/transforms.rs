//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode each durable transform tuple under its original input allowance.

use super::{continuation, invalid, Fields};
use crate::{
    catalog::transforms::{Transform, Transforms},
    SQLError,
};
use std::io::Read;
use uqa_core::{
    memory::{Budgeted, BudgetedMap, MemoryBudget},
    CancellationToken,
};

pub(in super::super) fn transforms(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<Transforms, SQLError> {
    continuation::read_registry(reader, memory, cancellation)
}

impl Transforms {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry::<Self>(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for Transforms {
    type Scratch = BudgetedMap<u32, ()>;
    const MAGIC: [u8; 8] = super::super::TRANSFORMS;

    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), BudgetedMap::new(memory))
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        result: &mut Self,
        oids: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let mut fields = [0; 5];
        for oid in &mut fields {
            *oid = u32::from_le_bytes(input.binary.array().await?);
        }
        let (key, row) =
            Transform::from_durable_oids(fields).ok_or_else(|| invalid("transform tuple"))?;
        if result
            .last_durable_key()
            .is_some_and(|previous| *previous >= key)
        {
            return Err(invalid("transform key order"));
        }
        if oids.insert(row.oid.get(), ())?.is_some() {
            return Err(invalid("duplicate transform OID"));
        }
        result.insert_image_entry(
            Budgeted::new(key, input.binary.memory.empty_reservation()),
            Budgeted::new(row, input.binary.memory.empty_reservation()),
        )?;
        Ok(())
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
