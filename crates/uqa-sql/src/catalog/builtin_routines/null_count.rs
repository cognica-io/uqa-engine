//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Variadic null counts have one non-strict, heterogeneous argument list.

use super::{lookup_catalog_name, operation_for_call, BuiltinRoutineCatalogEntry};
use crate::ast::{ExpressionPseudoType, FunctionBinding};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum NullCount {
    Nulls,
    NonNulls,
}

const fn declaration(
    oid: i64,
    name: &'static str,
    source: &'static str,
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        oid,
        name,
        source,
        kind: "f",
        strict: false,
        volatility: "i",
        parallel: "s",
        leakproof: false,
        return_type: crate::catalog::operators::OperandType::Int4 as i64,
        argument_types: &[ExpressionPseudoType::Any as i64],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
    }
}

const NULLS: BuiltinRoutineCatalogEntry = declaration(438, "num_nulls", "pg_num_nulls");
const NON_NULLS: BuiltinRoutineCatalogEntry = declaration(440, "num_nonnulls", "pg_num_nonnulls");

pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[NULLS, NON_NULLS];

impl NullCount {
    pub(super) const fn by_oid(oid: i64) -> Option<Self> {
        if oid == NULLS.oid {
            Some(Self::Nulls)
        } else if oid == NON_NULLS.oid {
            Some(Self::NonNulls)
        } else {
            None
        }
    }

    pub(crate) fn signature(self) -> &'static BuiltinRoutineCatalogEntry {
        match self {
            Self::Nulls => &NULLS,
            Self::NonNulls => &NON_NULLS,
        }
    }

    pub(crate) fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        operation_for_call(name, binding, Self::by_oid, |name| {
            lookup_catalog_name(name, |local| {
                ROUTINES
                    .iter()
                    .find(|entry| entry.name == local)
                    .and_then(|entry| Self::by_oid(entry.oid))
            })
        })
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    #[test]
    fn null_count_selection_uses_the_bound_procedure() {
        let mut binding = FunctionBinding::builtin_by_name(NON_NULLS.name, None);
        binding.builtin_oid = Some(NULLS.identity().nonzero_oid());
        assert_eq!(
            NullCount::for_call(NON_NULLS.name, Some(&binding)),
            Some(NullCount::Nulls)
        );
        binding.builtin = false;
        assert!(NullCount::for_call(NULLS.name, Some(&binding)).is_none());
        assert!(NullCount::for_call("app.num_nulls", None).is_none());
    }
}
