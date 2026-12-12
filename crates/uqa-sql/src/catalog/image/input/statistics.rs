//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode statistics definitions into an unpublished, budgeted registry.

use super::{continuation, expressions::payload, invalid, Fields};
use crate::{
    ast::StatisticsKind,
    catalog::statistics::{
        StatisticsKeys, StatisticsObject, StatisticsObjects, StatisticsSample, StatisticsSamples,
    },
    schema::statistics::MAX_DIMENSIONS,
    SQLError,
};
use std::num::NonZeroU32;
use uqa_core::{
    memory::{Budgeted, BudgetedMap, BudgetedVec, MemoryBudget},
    CancellationToken,
};

impl StatisticsObjects {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for StatisticsObjects {
    type Scratch = BudgetedMap<u32, ()>;
    const MAGIC: [u8; 8] = super::super::STATISTICS_OBJECTS;

    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), BudgetedMap::new(memory))
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        oids: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let key = input
            .durable_object_identity("statistics object name")
            .await?;
        if registry
            .last_durable_key()
            .is_some_and(|previous| previous >= &*key)
        {
            return Err(invalid("statistics object key order"));
        }
        let oid = NonZeroU32::new(input.catalog_oid().await?)
            .ok_or_else(|| invalid("statistics object OID"))?;
        if oids.insert(oid.get(), ())?.is_some() {
            return Err(invalid("duplicate statistics object OID"));
        }
        let owner = input.identity().await?;
        let table_oid = input.catalog_oid().await?;
        let target = if input.flag().await? {
            Some(i16::from_le_bytes(input.binary.array().await?))
        } else {
            None
        };
        let column_count = input.binary.count().await?;
        let expression_count = input.binary.count().await?;
        if column_count.saturating_add(expression_count) > MAX_DIMENSIONS {
            return Err(invalid("statistics dimensions"));
        }
        let mut kinds = BudgetedVec::new(input.binary.memory);
        for kind in StatisticsKind::ALL {
            if input.flag().await? {
                kinds.push(kind)?;
            }
        }
        let local = input.flag().await?;
        let inherited = input.flag().await?;
        let (kinds, mut memory) = kinds.into_parts();
        let columns = payload(input.image_values::<i16>(column_count).await?, &mut memory);
        let expressions = input.expressions(expression_count, &mut memory).await?;
        let mut samples = StatisticsSamples::default();
        for (is_inherited, present) in [(false, local), (true, inherited)] {
            if present {
                samples.replace(
                    is_inherited,
                    StatisticsSample {
                        ndistinct: payload(input.scalar_value().await?, &mut memory),
                        dependencies: payload(input.scalar_value().await?, &mut memory),
                        mcv: payload(input.scalar_value().await?, &mut memory),
                        expressions: payload(input.scalar_value().await?, &mut memory),
                    },
                );
            }
        }
        let row = StatisticsObject {
            samples,
            oid,
            owner,
            table_oid,
            target,
            temporary: false,
            keys: StatisticsKeys {
                columns,
                expressions,
                kinds,
            },
        };
        if !row.valid_definition() {
            return Err(invalid("statistics object definition"));
        }
        registry.insert_image_entry(key, Budgeted::new(row, memory))
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
