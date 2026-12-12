//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Build publication entries under the same catalog admission as other stored expressions.

use super::{continuation, expressions::payload, invalid, Fields};
use crate::{
    ast::PublishedActions,
    catalog::publications::{Publications, PublishedSchema, PublishedTable, StoredPublication},
    schema::constraint_metadata::CatalogOidClass,
    SQLError,
};
use std::num::NonZeroU32;
use uqa_core::{
    memory::{Budgeted, BudgetedMap, BudgetedVec, MemoryBudget},
    CancellationToken,
};

impl Publications {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry(memory, mutations, cancellation)
    }
}

type Claims = BudgetedMap<(u32, u32), ()>;

async fn claim(
    input: &mut Fields<'_>,
    claims: &mut Claims,
    class: CatalogOidClass,
) -> Result<NonZeroU32, SQLError> {
    let oid = input.catalog_oid().await?;
    if claims.insert((class.class_id(), oid), ())?.is_some() {
        return Err(invalid("duplicate publication catalog OID"));
    }
    Ok(NonZeroU32::new(oid).expect("validated catalog OID"))
}

impl continuation::CatalogEntries for Publications {
    type Scratch = Claims;
    const MAGIC: [u8; 8] = super::super::PUBLICATIONS;
    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), Claims::new(memory))
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        claims: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let name = input.ordered_name(registry.last_durable_key()).await?;
        if !StoredPublication::valid_name(&name) {
            return Err(invalid("publication name"));
        }
        let oid = claim(input, claims, CatalogOidClass::Publication).await?;
        let owner = input.identity().await?;
        let all_tables = input.flag().await?;
        let mut actions = PublishedActions::default();
        for &event in PublishedActions::EVENTS {
            if input.flag().await? {
                actions.enable(event);
            }
        }
        let via_root = input.flag().await?;
        let stored_generated = input.flag().await?;
        let table_count = input.binary.count().await?;
        let schema_count = input.binary.count().await?;
        let mut memory = input.binary.memory.empty_reservation();
        let mut tables = BudgetedVec::new(input.binary.memory);
        tables.reserve(table_count)?;
        for _ in 0..table_count {
            let oid = claim(input, claims, CatalogOidClass::PublicationRelation).await?;
            let relation =
                NonZeroU32::new(input.catalog_oid().await?).expect("validated relation OID");
            let count = input.binary.count().await?;
            let filtered = input.flag().await?;
            let columns = payload(input.image_values::<i16>(count).await?, &mut memory);
            let filter = if filtered {
                Some(payload(input.expression().await?, &mut memory))
            } else {
                None
            };
            tables.push(PublishedTable {
                oid,
                relation,
                columns,
                filter,
            })?;
        }
        let mut schemas = BudgetedVec::new(input.binary.memory);
        schemas.reserve(schema_count)?;
        for _ in 0..schema_count {
            let oid = claim(input, claims, CatalogOidClass::PublicationNamespace).await?;
            let namespace =
                NonZeroU32::new(input.catalog_oid().await?).expect("validated namespace OID");
            schemas.push(PublishedSchema { oid, namespace })?;
        }
        let (tables, allowance) = tables.into_parts();
        memory.absorb(allowance);
        let (schemas, allowance) = schemas.into_parts();
        memory.absorb(allowance);
        let row = StoredPublication {
            oid,
            owner,
            all_tables,
            actions,
            via_root,
            stored_generated,
            tables,
            schemas,
        };
        if !row.valid_definition() {
            return Err(invalid("publication definition"));
        }
        registry.insert_image_entry(name, Budgeted::new(row, memory))
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
