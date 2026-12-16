//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode ordered fixed-width catalog tuples under their original input allowance.

use super::{continuation, invalid, Fields};
use crate::{
    catalog::{
        casts::{Casts, StoredCast},
        index::operator_families::declared::{IndexSupport, StoredIndexSupport},
        operators::declared::{Operators, StoredOperator},
        transforms::{Transform, Transforms},
    },
    SQLError,
};
use std::io::Read;
use uqa_core::{
    memory::{Budgeted, BudgetedMap, MemoryBudget},
    CancellationToken,
};

macro_rules! fixed_records {
    ($read:ident, $registry:ident, $row:ident, $decode:ident, $width:expr, $magic:ident, $label:literal) => {
        pub(in super::super) fn $read(
            reader: &mut dyn Read,
            memory: &MemoryBudget,
            cancellation: &CancellationToken,
        ) -> Result<$registry, SQLError> {
            continuation::read_registry(reader, memory, cancellation)
        }

        impl $registry {
            pub fn image_input(
                memory: &MemoryBudget,
                mutations: &MemoryBudget,
                cancellation: &CancellationToken,
            ) -> Result<super::CatalogImageInput<Self>, SQLError> {
                continuation::registry::<Self>(memory, mutations, cancellation)
            }
        }

        impl continuation::CatalogEntries for $registry {
            type Scratch = BudgetedMap<u32, ()>;
            const MAGIC: [u8; 8] = super::super::$magic;

            fn create(memory: &MemoryBudget) -> (Self, Self::Scratch) {
                (Self::with_budget(memory), BudgetedMap::new(memory))
            }

            async fn read_entry(
                input: &mut Fields<'_>,
                result: &mut Self,
                oids: &mut Self::Scratch,
            ) -> Result<(), SQLError> {
                let mut fields = [0; $width];
                for oid in &mut fields {
                    *oid = u32::from_le_bytes(input.binary.array().await?);
                }
                let (key, row) =
                    $row::$decode(fields).ok_or_else(|| invalid(concat!($label, " tuple")))?;
                if result
                    .last_durable_key()
                    .is_some_and(|previous| *previous >= key)
                {
                    return Err(invalid(concat!($label, " key order")));
                }
                if oids.insert(row.oid.get(), ())?.is_some() {
                    return Err(invalid(concat!("duplicate ", $label, " OID")));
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
    };
}
fixed_records!(
    transforms,
    Transforms,
    Transform,
    from_durable_oids,
    5,
    TRANSFORMS,
    "transform"
);
fixed_records!(
    casts,
    Casts,
    StoredCast,
    from_fields,
    StoredCast::WIDTH,
    CASTS,
    "cast"
);
fixed_records!(
    index_support,
    IndexSupport,
    StoredIndexSupport,
    from_fields,
    StoredIndexSupport::WIDTH,
    INDEX_SUPPORT,
    "index support"
);
fixed_records!(
    operators,
    Operators,
    StoredOperator,
    from_fields,
    StoredOperator::WIDTH,
    OPERATORS,
    "operator"
);
