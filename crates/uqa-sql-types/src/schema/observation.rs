//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Live schema storage shared by prepared plans and row-producing portals.

use super::{RowSchema, SchemaColdMetadata, SchemaIndex, ScoreSource};
use uqa_core::memory::{AllocationObserver, ObserveAllocations};
use uqa_core::ValueRetentionError;

// Destructure every field so new storage needs an explicit ownership decision.
macro_rules! fields {
    ($ty:ty, [$($owned:ident),*], [$($inline:ident),*]) => {
        impl uqa_core::memory::ObserveAllocations for $ty {
            fn observe_allocations<'a>(&'a self, observer: &mut uqa_core::memory::AllocationObserver<'a, '_>) -> Result<(), uqa_core::ValueRetentionError> {
                let Self { $($owned,)* $($inline: _,)* } = self;
                $(observer.child($owned)?;)*
                Ok(())
            }
        }
    };
}
pub(super) use fields;

impl ObserveAllocations for RowSchema {
    fn observe_allocations<'a>(
        &'a self,
        observer: &mut AllocationObserver<'a, '_>,
    ) -> Result<(), ValueRetentionError> {
        observer.child(&*self.index)
    }
}

fields!(ScoreSource, [qualifier, column], []);
fields!(
    SchemaIndex,
    [
        columns,
        identities,
        slots,
        exact,
        unqualified,
        qualified,
        aliases,
        executor_attributes,
        ambiguous_unqualified,
        ambiguous_qualified,
        cold
    ],
    [physical_width, _memory]
);
fields!(
    SchemaColdMetadata,
    [
        collations,
        row_types,
        row_presence,
        record_fields,
        columns,
        aliases,
        executor_attribute_types,
        score_sources,
        wildcard_hidden,
        binding_only,
        open_qualifiers,
        lateral_restrictions
    ],
    [identity_layout, local_width]
);
