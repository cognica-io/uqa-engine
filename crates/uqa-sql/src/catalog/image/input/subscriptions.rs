//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Reconstruct subscription settings and reject duplicate identities or malformed definitions.

use super::{continuation, expressions::payload, invalid, metadata::Identities, Fields};
use crate::{
    ast::SubscriptionStream,
    catalog::subscriptions::{
        StoredSubscription, SubscriptionRelation, SubscriptionRelationState, SubscriptionTwoPhase,
        Subscriptions,
    },
    SQLError,
};
use std::num::NonZeroU32;
use uqa_core::{
    memory::{Budgeted, BudgetedVec, MemoryBudget},
    CancellationToken,
};

impl Subscriptions {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for Subscriptions {
    type Scratch = Identities;
    const MAGIC: [u8; 8] = super::super::SUBSCRIPTIONS;

    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), Identities::new(memory))
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        claims: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let name = input.ordered_name(registry.last_durable_key()).await?;
        if !StoredSubscription::valid_name(&name) {
            return Err(invalid("subscription name"));
        }
        let oid = input.catalog_oid().await?;
        claims.oid(oid)?;
        let oid = NonZeroU32::new(oid).expect("validated subscription OID");
        let owner = input.identity().await?;
        let skip_lsn = u64::from_le_bytes(input.binary.array().await?);
        let enabled = input.flag().await?;
        let binary = input.flag().await?;
        let streaming = SubscriptionStream::from_catalog_code(input.binary.array::<1>().await?[0])
            .ok_or_else(|| invalid("subscription streaming mode"))?;
        let two_phase =
            SubscriptionTwoPhase::from_catalog_code(input.binary.array::<1>().await?[0])
                .ok_or_else(|| invalid("subscription two-phase state"))?;
        let disable_on_error = input.flag().await?;
        let password_required = input.flag().await?;
        let run_as_owner = input.flag().await?;
        let failover = input.flag().await?;
        let slot_name_from_subscription = input.flag().await?;
        let mut memory = input.binary.memory.empty_reservation();
        let connection = payload(input.text_without_nul().await?, &mut memory);
        let slot_name = payload(input.optional_text_without_nul().await?, &mut memory);
        let synchronous_commit = payload(input.text_without_nul().await?, &mut memory);
        let origin = payload(input.text_without_nul().await?, &mut memory);
        let publication_count = input.binary.count().await?;
        let count = input.binary.count().await?;
        let publications = payload(
            input.image_values::<String>(publication_count).await?,
            &mut memory,
        );
        let mut relations = BudgetedVec::new(input.binary.memory);
        relations.reserve(count)?;
        for _ in 0..count {
            let relation =
                NonZeroU32::new(input.catalog_oid().await?).expect("validated relation OID");
            let state =
                SubscriptionRelationState::from_catalog_code(input.binary.array::<1>().await?[0])
                    .ok_or_else(|| invalid("subscription relation state"))?;
            let lsn = u64::from_le_bytes(input.binary.array().await?);
            relations.push(SubscriptionRelation {
                relation,
                state,
                lsn,
            })?;
        }
        let (relations, allowance) = relations.into_parts();
        memory.absorb(allowance);
        let row = StoredSubscription {
            oid,
            owner,
            skip_lsn,
            enabled,
            binary,
            streaming,
            two_phase,
            disable_on_error,
            password_required,
            run_as_owner,
            failover,
            connection,
            slot_name,
            slot_name_from_subscription,
            synchronous_commit,
            publications,
            origin,
            relations,
        };
        let control = uqa_core::memory::ProductionControl::new(
            input.binary.memory,
            input.binary.cancellation,
            input.binary.cancellation,
        );
        row.validate_record(&control)?;
        registry.insert_image_entry(name, Budgeted::new(row, memory))
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
