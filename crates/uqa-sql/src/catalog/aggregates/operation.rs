//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in aggregate implementations selected by the SQL catalog.

use crate::ast::FunctionBinding;

// Declarations shared by unbound syntax and the bootstrap overload table. The
// latter selects its operation at compile time, before a call can be renamed.
macro_rules! aggregate_operations {
    ($($kind:ident => $identifier:literal),+ $(,)?) => {
        #[derive(Debug, Clone, Copy, PartialEq, Eq)]
        pub enum AggregateOperation {
            $($kind,)+
        }

        impl AggregateOperation {
            /// Resolve a local identifier before namespace or overload selection.
            pub(crate) const fn local(name: &str) -> Option<Self> {
                $(if name.eq_ignore_ascii_case($identifier) {
                    return Some(Self::$kind);
                })+
                None
            }

            #[must_use]
            pub const fn identifier(self) -> &'static str {
                match self {
                    $(Self::$kind => $identifier,)+
                }
            }
        }
    };
}

aggregate_operations! {
    Count => "count",
    Sum => "sum",
    Average => "avg",
    Minimum => "min",
    Maximum => "max",
    StringAggregate => "string_agg",
    ArrayAggregate => "array_agg",
    BoolAnd => "bool_and",
    Every => "every",
    BoolOr => "bool_or",
    StandardDeviation => "stddev",
    SampleStandardDeviation => "stddev_samp",
    PopulationStandardDeviation => "stddev_pop",
    Variance => "variance",
    SampleVariance => "var_samp",
    PopulationVariance => "var_pop",
    ContinuousPercentile => "percentile_cont",
    DiscretePercentile => "percentile_disc",
    Mode => "mode",
    JSONAggregate => "json_agg",
    JSONBAggregate => "jsonb_agg",
    JSONObjectAggregate => "json_object_agg",
    JSONBObjectAggregate => "jsonb_object_agg",
}

impl AggregateOperation {
    /// A selected routine OID is authoritative. Unbound calls still use name
    /// resolution, including declarations retained before overload binding.
    pub fn resolve(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        crate::catalog::builtin_routines::operation_for_call(
            name,
            binding,
            |oid| super::signatures::by_oid(oid)?.operation,
            |identity| {
                crate::catalog::builtin_routines::lookup_catalog_name(identity, |local| {
                    Self::local(local).filter(|operation| operation.identifier() == local)
                })
            },
        )
    }

    #[must_use]
    pub const fn is_ordered_set(self) -> bool {
        matches!(
            self,
            Self::ContinuousPercentile | Self::DiscretePercentile | Self::Mode
        )
    }

    #[must_use]
    pub const fn is_json_object(self) -> bool {
        matches!(self, Self::JSONObjectAggregate | Self::JSONBObjectAggregate)
    }

    #[must_use]
    pub const fn is_json_array(self) -> bool {
        matches!(self, Self::JSONAggregate | Self::JSONBAggregate)
    }
}

#[cfg(test)]
mod tests {
    use super::{AggregateOperation as Op, FunctionBinding};
    use crate::catalog::builtin_routines::declaration_oid;
    use uqa_core::memory::ProductionControl;

    #[test]
    fn aggregate_lookup_respects_namespaces_and_selected_overloads() {
        for name in ["sum", "PG_CATALOG.SUM", r#""pg_catalog"."sum""#] {
            assert_eq!(Op::resolve(name, None), Some(Op::Sum), "{name}");
        }
        for name in ["other.sum", r#""pg_catalog"."SUM""#, r#""pg_catalog.sum""#] {
            assert_eq!(Op::resolve(name, None), None, "{name}");
        }
        let mut binding = FunctionBinding::builtin_by_name("pg_catalog.max", None);
        for (name, expected) in [("pg_catalog.sum", Some(Op::Sum)), ("pg_catalog.abs", None)] {
            binding.builtin_oid = Some(
                declaration_oid(
                    name,
                    &["integer".into()],
                    &ProductionControl::uncontrolled(),
                )
                .unwrap()
                .expect("selected integer overload"),
            );
            assert_eq!(Op::resolve("count", Some(&binding)), expected, "{name}");
        }
        binding.builtin = false;
        binding.builtin_oid = None;
        binding.name = "sum".into();
        assert_eq!(Op::resolve("sum", Some(&binding)), None);
    }
}
