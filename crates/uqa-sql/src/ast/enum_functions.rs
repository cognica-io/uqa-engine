//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use serde::{Deserialize, Serialize};

/// Operation selected for one call of an `anyenum` support function. The bound call carries the concrete enum type, because `enum_first`, `enum_last` and `enum_range` read only their argument's type.
#[derive(Debug, Clone, Copy, PartialEq, Eq, Serialize, Deserialize)]
pub enum EnumFunctionOperation {
    First,
    Last,
    Range,
    BoundedRange,
    Compare,
    Equal,
    NotEqual,
    Less,
    Greater,
    LessEqual,
    GreaterEqual,
    Smaller,
    Larger,
    Hash,
    ExtendedHash,
}

impl EnumFunctionOperation {
    /// Ordering support calls retain the actual enum type selected on their first slow comparison.
    #[must_use]
    pub const fn uses_comparison_state(self) -> bool {
        matches!(
            self,
            Self::Compare
                | Self::Less
                | Self::Greater
                | Self::LessEqual
                | Self::GreaterEqual
                | Self::Smaller
                | Self::Larger
        )
    }

    /// Resolve a local `pg_catalog` routine name and argument count to its operation.
    #[must_use]
    pub fn from_call(name: &str, argument_count: usize) -> Option<Self> {
        crate::catalog::builtin_routines::lookup_catalog_name(name, |local| {
            crate::catalog::builtin_routines::bootstrap_routines_named(local)
                .iter()
                .filter(|entry| entry.argument_types.len() == argument_count)
                .find_map(|entry| Self::by_oid(entry.oid))
        })
    }

    /// Whether any overload of this routine name is an enum support function.
    #[must_use]
    pub fn is_routine_name(name: &str) -> bool {
        (1..=2).any(|count| Self::from_call(name, count).is_some())
    }
}
