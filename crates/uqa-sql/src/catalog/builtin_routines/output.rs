//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Native calls that invoke SQL value output. A bound built-in keeps its
//! selected operation even if a display name or search path changes.

use super::BuiltinRoutineCatalogEntry;
use crate::ast::{FunctionBinding, FunctionDispatch};

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum JSONOutput {
    Scalar { binary: bool },
    Record,
    Array,
    BuildArray { binary: bool },
    BuildObject { binary: bool },
}

impl JSONOutput {
    pub(crate) const fn binary(self) -> bool {
        match self {
            Self::Scalar { binary }
            | Self::BuildArray { binary }
            | Self::BuildObject { binary } => binary,
            Self::Record | Self::Array => false,
        }
    }

    pub(crate) const fn variadic(self) -> bool {
        matches!(self, Self::BuildArray { .. } | Self::BuildObject { .. })
    }

    pub(crate) fn accepts(self, count: usize) -> bool {
        match self {
            Self::Scalar { .. } => count == 1,
            Self::Array | Self::Record => matches!(count, 1 | 2),
            Self::BuildArray { .. } | Self::BuildObject { .. } => true,
        }
    }
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum Quoting {
    Identifier,
    Literal,
    Nullable,
}

#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(crate) enum ValueOutput {
    JSON(JSONOutput),
    Text,
    Quote(Quoting),
    ArrayToString,
    Concatenate,
}

// PostgreSQL 18 pg_proc. Define each procedure together with its operation.
// The catalog, lookup by procedure identity and overload properties all use
// the same rows.
macro_rules! output_routines {
    ($(($oid:literal, $name:literal, $args:expr, $result:literal, $strict:literal,
        $volatility:literal, $source:literal, $op:expr)),+ $(,)?) => {
        pub(super) const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
            $(BuiltinRoutineCatalogEntry {
                oid: $oid, name: $name, kind: "f", strict: $strict,
                volatility: $volatility, parallel: "s", leakproof: false,
                return_type: $result, argument_types: $args, argument_names: &[],
                default_arguments: 0, argument_defaults: None, source: $source,
            }),+
        ];

        impl ValueOutput {
            pub(super) const fn by_oid(oid: i64) -> Option<Self> {
                match oid {
                    $($oid => Some($op),)+
                    _ => None,
                }
            }
        }
    };
}

use ValueOutput::{ArrayToString, Quote, JSON};
output_routines! {
    (384, "array_to_string", &[2277, 25, 25], 25, false, "s", "array_to_text_null", ArrayToString),
    (395, "array_to_string", &[2277, 25], 25, true, "s", "array_to_text", ArrayToString),
    (1282, "quote_ident", &[25], 25, true, "i", "quote_ident", Quote(Quoting::Identifier)),
    (1283, "quote_literal", &[25], 25, true, "i", "quote_literal", Quote(Quoting::Literal)),
    (1285, "quote_literal", &[2283], 25, true, "s", "select pg_catalog.quote_literal($1::pg_catalog.text)", Quote(Quoting::Literal)),
    (1289, "quote_nullable", &[25], 25, false, "i", "quote_nullable", Quote(Quoting::Nullable)),
    (1290, "quote_nullable", &[2283], 25, false, "s", "select pg_catalog.quote_nullable($1::pg_catalog.text)", Quote(Quoting::Nullable)),
    (3153, "array_to_json", &[2277], 114, true, "s", "array_to_json", JSON(JSONOutput::Array)),
    (3154, "array_to_json", &[2277, 16], 114, true, "s", "array_to_json_pretty", JSON(JSONOutput::Array)),
    (3155, "row_to_json", &[2249], 114, true, "s", "row_to_json", JSON(JSONOutput::Record)),
    (3156, "row_to_json", &[2249, 16], 114, true, "s", "row_to_json_pretty", JSON(JSONOutput::Record)),
    (3176, "to_json", &[2283], 114, true, "s", "to_json", JSON(JSONOutput::Scalar { binary: false })),
    (3787, "to_jsonb", &[2283], 3802, true, "s", "to_jsonb", JSON(JSONOutput::Scalar { binary: true })),
    (3198, "json_build_array", &[2276], 114, false, "s", "json_build_array", JSON(JSONOutput::BuildArray { binary: false })),
    (3199, "json_build_array", &[], 114, false, "s", "json_build_array_noargs", JSON(JSONOutput::BuildArray { binary: false })),
    (3200, "json_build_object", &[2276], 114, false, "s", "json_build_object", JSON(JSONOutput::BuildObject { binary: false })),
    (3201, "json_build_object", &[], 114, false, "s", "json_build_object_noargs", JSON(JSONOutput::BuildObject { binary: false })),
    (3271, "jsonb_build_array", &[2276], 3802, false, "s", "jsonb_build_array", JSON(JSONOutput::BuildArray { binary: true })),
    (3272, "jsonb_build_array", &[], 3802, false, "s", "jsonb_build_array_noargs", JSON(JSONOutput::BuildArray { binary: true })),
    (3273, "jsonb_build_object", &[2276], 3802, false, "s", "jsonb_build_object", JSON(JSONOutput::BuildObject { binary: true })),
    (3274, "jsonb_build_object", &[], 3802, false, "s", "jsonb_build_object_noargs", JSON(JSONOutput::BuildObject { binary: true })),
}

impl ValueOutput {
    pub(crate) fn native(local: &str) -> Option<Self> {
        super::bootstrap_routines_named(local)
            .iter()
            .find_map(|entry| Self::by_oid(entry.oid))
    }

    pub(crate) fn signature(
        local: &str,
        count: usize,
    ) -> Option<&'static BuiltinRoutineCatalogEntry> {
        super::bootstrap_routines_named(local)
            .iter()
            .copied()
            .find(|entry| {
                Self::by_oid(entry.oid).is_some()
                    && (entry.argument_types.len() == count || entry.variadic_type() != 0)
            })
    }

    pub(crate) fn for_signature(
        name: &str,
        binding: Option<&FunctionBinding>,
        count: usize,
    ) -> Option<&'static BuiltinRoutineCatalogEntry> {
        super::operation_for_call(
            name,
            binding,
            |oid| Self::by_oid(oid).and_then(|_| super::bootstrap_routine_by_oid(oid)),
            |name| {
                super::lookup_catalog_name(name, |local| {
                    Self::signature(local, count)?;
                    let types = binding
                        .map(|b| b.argument_types.as_slice())
                        .unwrap_or_default();
                    let exact = super::declaration_oid(
                        local,
                        types,
                        &uqa_core::memory::ProductionControl::uncontrolled(),
                    )
                    .ok()
                    .flatten()
                    .and_then(|oid| super::bootstrap_routine_by_oid(i64::from(oid.get())));
                    // A legacy call without input types takes the most restrictive
                    // volatility among its arity-compatible output overloads.
                    exact.or_else(|| {
                        super::bootstrap_routines_named(local)
                            .iter()
                            .copied()
                            .filter(|entry| {
                                entry.argument_types.len() == count || entry.variadic_type() != 0
                            })
                            .max_by_key(|entry| entry.volatility)
                    })
                })
            },
        )
    }

    pub(crate) fn json(local: &str) -> Option<JSONOutput> {
        match Self::native(local) {
            Some(Self::JSON(op)) => Some(op),
            _ => None,
        }
    }

    pub(crate) fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        if let Some(binding) = binding.filter(|b| b.builtin && b.object_id.is_none()) {
            match binding.dispatch {
                Some(FunctionDispatch::TextOutput(_)) => return Some(Self::Text),
                Some(FunctionDispatch::Concat { .. }) => return Some(Self::Concatenate),
                _ => {}
            }
        }
        super::identities::operation_for_call(
            name,
            binding,
            |oid| {
                Self::by_oid(oid)
                    .or_else(|| super::TextOutputFunction::by_oid(oid).map(|_| Self::Text))
            },
            |name| {
                super::lookup_catalog_name(name, |local| {
                    if local == "concat_op" {
                        return Some(Self::Concatenate);
                    }
                    super::bootstrap_routines_named(local)
                        .iter()
                        .find_map(|entry| {
                            Self::by_oid(entry.oid).or_else(|| {
                                super::TextOutputFunction::by_oid(entry.oid).map(|_| Self::Text)
                            })
                        })
                })
            },
        )
    }
}
