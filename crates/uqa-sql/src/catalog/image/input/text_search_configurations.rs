//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode ordered configurations and their dictionary references before catalog publication.

use super::{continuation, invalid, Fields};
use crate::{
    catalog::text_search::configurations::{Configuration, ConfigurationChange, Configurations},
    SQLError,
};
use std::io::Read;
use uqa_core::{
    memory::{Budgeted, BudgetedVec, MemoryBudget},
    CancellationToken,
};

pub(in super::super) fn text_search_configurations(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<Configurations, SQLError> {
    continuation::read_registry(reader, memory, cancellation)
}

impl Configurations {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry::<Self>(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for Configurations {
    type Scratch = ();
    const MAGIC: [u8; 8] = super::super::TEXT_SEARCH_CONFIGURATIONS;

    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), ())
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        (): &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let oid = input.catalog_oid().await?;
        if registry.last_durable_key().is_some_and(|&last| last >= oid) {
            return Err(invalid("text search configuration key order"));
        }
        let mut memory = input.binary.memory.empty_reservation();
        let change = if input.flag().await? {
            let (identity, names) = input
                .durable_object_identity("text search configuration name")
                .await?
                .into_parts();
            memory.absorb(names);
            let owner = input.identity().await?;
            let parser = input.catalog_oid().await?;
            let count = input.binary.count().await?;
            let mut mappings = BudgetedVec::new(input.binary.memory);
            mappings.reserve(count)?;
            for _ in 0..count {
                input.binary.checkpoint().await?;
                let token = i32::from_le_bytes(input.binary.array().await?);
                let dictionary = input.catalog_oid().await?;
                Configuration::validate_mapping(mappings.last().copied(), token, dictionary)?;
                mappings.push((token, dictionary))?;
            }
            let (mappings, entries) = mappings.into_parts();
            memory.absorb(entries);
            ConfigurationChange::Defined(Configuration {
                identity,
                owner,
                parser,
                mappings,
            })
        } else {
            ConfigurationChange::Removed
        };
        change.validate_header(oid)?;
        registry.insert_image_entry(
            Budgeted::new(oid, input.binary.memory.empty_reservation()),
            Budgeted::new(change, memory),
        )
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
