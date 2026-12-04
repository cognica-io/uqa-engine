//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode the ordered OID records of a captured collation registry.

use super::{continuation, expressions::payload, invalid, Fields};
use crate::{
    catalog::collations::{
        registry::{CollationChange, CollationDefinitions, StoredCollation},
        CollationDefinition, CollationLocale,
    },
    SQLError,
};
use std::io::Read;
use uqa_core::{
    memory::{Budgeted, MemoryBudget},
    CancellationToken,
};

pub(in super::super) fn collation_definitions(
    reader: &mut dyn Read,
    memory: &MemoryBudget,
    cancellation: &CancellationToken,
) -> Result<CollationDefinitions, SQLError> {
    continuation::read_registry(reader, memory, cancellation)
}

impl CollationDefinitions {
    pub fn image_input(
        memory: &MemoryBudget,
        mutations: &MemoryBudget,
        cancellation: &CancellationToken,
    ) -> Result<super::CatalogImageInput<Self>, SQLError> {
        continuation::registry::<Self>(memory, mutations, cancellation)
    }
}

impl continuation::CatalogEntries for CollationDefinitions {
    type Scratch = ();
    const MAGIC: [u8; 8] = super::super::COLLATION_DEFINITIONS;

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
            return Err(invalid("collation OID order"));
        }
        let mut memory = input.binary.memory.empty_reservation();
        let change = if input.flag().await? {
            let identity = payload(
                input.durable_object_identity("collation name").await?,
                &mut memory,
            );
            let owner = input.identity().await?;
            let locale = match input.binary.array().await? {
                [b'd'] => CollationLocale::DatabaseDefault,
                [b'b'] => {
                    CollationLocale::Builtin(payload(input.text_without_nul().await?, &mut memory))
                }
                [b'c'] => CollationLocale::Libc {
                    collate: payload(input.text_without_nul().await?, &mut memory),
                    ctype: payload(input.text_without_nul().await?, &mut memory),
                },
                [b'i'] => CollationLocale::ICU {
                    locale: payload(input.text_without_nul().await?, &mut memory),
                    rules: payload(input.optional_text_without_nul().await?, &mut memory),
                },
                _ => return Err(invalid("collation provider")),
            };
            let deterministic = input.flag().await?;
            let encoding = i32::from_le_bytes(input.binary.array().await?);
            let version = payload(input.optional_text_without_nul().await?, &mut memory);
            CollationChange::Defined(StoredCollation {
                identity,
                owner,
                definition: CollationDefinition {
                    locale,
                    deterministic,
                    encoding,
                    version,
                },
            })
        } else {
            CollationChange::Removed
        };
        change.validate_durable_header(oid)?;
        registry.insert_image_entry(
            Budgeted::new(oid, input.binary.memory.empty_reservation()),
            Budgeted::new(change, memory),
        )
    }

    fn finish(self, mutations: &MemoryBudget) -> Self {
        self.into_mutation_budget(mutations)
    }
}
