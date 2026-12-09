//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Read database event triggers in catalog-name order with bounded storage for filters.

use super::{continuation, invalid, Fields};
use crate::{
    ast::EventEnableMode,
    catalog::events::{DatabaseEvent, EventTriggerSelection, EventTriggers, StoredEventTrigger},
    SQLError,
};
use std::{io::Read, num::NonZeroU32};
use uqa_core::{
    memory::{Budgeted, BudgetedMap, BudgetedVec, MemoryBudget},
    CancellationToken,
};

pub(in super::super) fn event_triggers(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<EventTriggers, SQLError> {
    continuation::read_registry(reader, memory, cancellation)
}

impl EventTriggers {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry::<Self>(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for EventTriggers {
    type Scratch = BudgetedMap<u32, ()>;
    const MAGIC: [u8; 8] = super::super::EVENT_TRIGGERS;

    fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
        (Self::with_budget(memory), BudgetedMap::new(memory))
    }

    async fn read_entry(
        input: &mut Fields<'_>,
        registry: &mut Self,
        oids: &mut Self::Scratch,
    ) -> Result<(), SQLError> {
        let name = input.ordered_name(registry.last_durable_key()).await?;
        if !StoredEventTrigger::valid_name(&name) {
            return Err(invalid("event trigger name"));
        }
        let oid = NonZeroU32::new(input.catalog_oid().await?).expect("validated catalog OID");
        if oids.insert(oid.get(), ())?.is_some() {
            return Err(invalid("duplicate event trigger OID"));
        }
        let owner = input.identity().await?;
        let function_oid =
            NonZeroU32::new(input.catalog_oid().await?).expect("validated routine OID");
        let enabled = EventEnableMode::from_catalog_code(&input.binary.text().await?)
            .ok_or_else(|| invalid("event trigger enable mode"))?;
        let event = DatabaseEvent::from_name(&input.binary.text().await?)
            .ok_or_else(|| invalid("event trigger event name"))?;
        let mut memory = input.binary.memory.empty_reservation();
        let tags = if input.flag().await? {
            let count = input.binary.count().await?;
            if event == DatabaseEvent::Login || count == 0 {
                return Err(invalid("event trigger tag filter"));
            }
            let mut values = BudgetedVec::new(input.binary.memory);
            values.reserve(count)?;
            for _ in 0..count {
                let text = input.binary.text().await?;
                let tag = event
                    .stored_tag(&text)
                    .ok_or_else(|| invalid("event trigger command tag"))?;
                values.push(tag)?;
            }
            let (values, reservation) = values.into_parts();
            memory.absorb(reservation);
            Some(values)
        } else {
            None
        };
        registry.insert_image_entry(
            name,
            Budgeted::new(
                StoredEventTrigger {
                    oid,
                    owner,
                    function_oid,
                    enabled,
                    selection: EventTriggerSelection { event, tags },
                },
                memory,
            ),
        )
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
