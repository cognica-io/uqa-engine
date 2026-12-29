//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` 18 array inspection routines and the input, output, binary and statistics identities referenced by array `pg_type` rows.

use super::BuiltinRoutineCatalogEntry;

const fn routine(
    oid: i64,
    name: &'static str,
    return_type: i64,
    argument_types: &'static [i64],
) -> BuiltinRoutineCatalogEntry {
    super::strict_scalar(oid, name, argument_types, return_type, "s", false)
}

const fn inspection(
    oid: i64,
    name: &'static str,
    return_type: i64,
    argument_types: &'static [i64],
    source: &'static str,
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        volatility: "i",
        source,
        ..routine(oid, name, return_type, argument_types)
    }
}

const fn compatible(
    oid: i64,
    name: &'static str,
    result: i64,
    inputs: &'static [i64],
    source: &'static str,
) -> BuiltinRoutineCatalogEntry {
    BuiltinRoutineCatalogEntry {
        strict: false,
        ..inspection(oid, name, result, inputs, source)
    }
}

pub(super) const STRING_TO_ARRAY: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    strict: false,
    ..inspection(394, "string_to_array", 1009, &[25, 25], "text_to_array")
};

pub(super) const STRING_TO_ARRAY_NULL: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    strict: false,
    ..inspection(
        376,
        "string_to_array",
        1009,
        &[25, 25, 25],
        "text_to_array_null",
    )
};

pub const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    compatible(3167, "array_remove", 5078, &[5078, 5077], "array_remove"),
    compatible(
        3168,
        "array_replace",
        5078,
        &[5078, 5077, 5077],
        "array_replace",
    ),
    compatible(3277, "array_position", 23, &[5078, 5077], "array_position"),
    compatible(
        3278,
        "array_position",
        23,
        &[5078, 5077, 23],
        "array_position_start",
    ),
    compatible(
        3279,
        "array_positions",
        1007,
        &[5078, 5077],
        "array_positions",
    ),
    compatible(378, "array_append", 5078, &[5078, 5077], "array_append"),
    STRING_TO_ARRAY,
    STRING_TO_ARRAY_NULL,
    SAMPLE,
    inspection(747, "array_dims", 25, &[2277], "array_dims"),
    inspection(748, "array_ndims", 23, &[2277], "array_ndims"),
    inspection(2091, "array_lower", 23, &[2277, 23], "array_lower"),
    inspection(2092, "array_upper", 23, &[2277, 23], "array_upper"),
    inspection(2176, "array_length", 23, &[2277, 23], "array_length"),
    inspection(3179, "cardinality", 23, &[2277], "array_cardinality"),
    routine(750, "array_in", 2277, &[2275, 26, 23]),
    routine(751, "array_out", 2275, &[2277]),
    routine(2400, "array_recv", 2277, &[2281, 26, 23]),
    routine(2401, "array_send", 17, &[2277]),
    routine(3816, "array_typanalyze", 16, &[2281]),
];

/// Polymorphic argument positions are declared by `pg_proc`. A trailing fixed parameter, such as the starting offset of `array_position`, does not participate in common element selection.
#[derive(Clone, Copy)]
pub(crate) struct CompatibleArrayCall(&'static BuiltinRoutineCatalogEntry);

impl CompatibleArrayCall {
    const ARRAY: i64 = crate::ast::ExpressionPseudoType::AnyCompatibleArray as i64;
    const ELEMENT: i64 = crate::ast::ExpressionPseudoType::AnyCompatible as i64;

    pub(crate) fn selected(entry: &'static BuiltinRoutineCatalogEntry) -> Option<Self> {
        entry
            .argument_types
            .contains(&Self::ARRAY)
            .then_some(Self(entry))
    }

    pub(crate) fn for_call(
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
        count: usize,
    ) -> Option<Self> {
        super::operation_for_call(
            name,
            binding,
            |oid| super::bootstrap_routine_by_oid(oid).and_then(Self::selected),
            |name| {
                super::lookup_catalog_name(name, |local| {
                    let mut entries = super::bootstrap_routines_named(local)
                        .iter()
                        .copied()
                        .filter_map(Self::selected);
                    let first = entries.next()?;
                    if first.arity() == count {
                        return Some(first);
                    }
                    Some(entries.find(|item| item.arity() == count).unwrap_or(first))
                })
            },
        )
    }

    pub(crate) fn arity(self) -> usize {
        self.0.argument_types.len()
    }
    pub(crate) fn width(self) -> usize {
        self.0
            .argument_types
            .iter()
            .take_while(|&&oid| matches!(oid, Self::ARRAY | Self::ELEMENT))
            .count()
    }
    pub(crate) fn is_array(self, position: usize) -> bool {
        self.0.argument_types.get(position) == Some(&Self::ARRAY)
    }
    pub(crate) fn fixed_parameters(
        self,
    ) -> impl Iterator<Item = (usize, &'static crate::ColumnType)> {
        self.0
            .argument_types
            .iter()
            .enumerate()
            .skip(self.width())
            .map(|(position, &oid)| {
                let oid = u32::try_from(oid).expect("catalog type OID");
                (
                    position,
                    crate::catalog::type_metadata::builtin_scalar_type(oid)
                        .expect("fixed argument type"),
                )
            })
    }
    pub(crate) fn result(self) -> i64 {
        self.0.return_type
    }
    pub(crate) fn returns_array(self) -> bool {
        self.result() == Self::ARRAY
    }
}

/// The concrete array type of a non-compatible polymorphic result is fixed by its input.
#[derive(Clone, Copy)]
pub(crate) enum ArrayResult {
    Input,
    Sample,
    Element,
}

impl ArrayResult {
    pub(crate) fn selected(entry: &BuiltinRoutineCatalogEntry) -> Option<Self> {
        let array = crate::catalog::operators::OperandType::AnyArray as i64;
        if entry.return_type != array {
            return None;
        }
        let first = *entry.argument_types.first()?;
        if entry.oid == SAMPLE.oid {
            Some(Self::Sample)
        } else if first == array {
            Some(Self::Input)
        } else if first == crate::ast::ExpressionPseudoType::AnyElement as i64 {
            Some(Self::Element)
        } else {
            None
        }
    }

    pub(crate) fn for_call(
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
    ) -> Option<Self> {
        super::operation_for_call(
            name,
            binding,
            |oid| Self::selected(super::bootstrap_routine_by_oid(oid)?),
            |name| {
                super::lookup_catalog_name(name, |local| {
                    super::bootstrap_routines_named(local)
                        .iter()
                        .copied()
                        .find_map(Self::selected)
                })
            },
        )
    }
}

pub(crate) const SAMPLE: BuiltinRoutineCatalogEntry =
    super::strict_scalar(6216, "array_sample", &[2277, 23], 2277, "v", false);

pub(super) const REVERSE: BuiltinRoutineCatalogEntry =
    inspection(6381, "array_reverse", 2277, &[2277], "array_reverse");
pub(super) const SORT: BuiltinRoutineCatalogEntry =
    inspection(6388, "array_sort", 2277, &[2277], "array_sort");
pub(super) const SORT_ORDER: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    argument_names: &["array", "descending"],
    ..inspection(
        6389,
        SORT.name,
        SORT.return_type,
        &[2277, 16],
        "array_sort_order",
    )
};
pub(super) const SORT_NULLS: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    argument_names: &["array", "descending", "nulls_first"],
    ..inspection(
        6390,
        SORT.name,
        SORT.return_type,
        &[2277, 16, 16],
        "array_sort_order_nulls_first",
    )
};

/// Transform calls bind named slots and boolean options before selecting the polymorphic result.
#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum ArrayTransform {
    Sort,
    Reverse,
}

impl ArrayTransform {
    fn entries(self) -> &'static [BuiltinRoutineCatalogEntry] {
        match self {
            Self::Sort => &[SORT, SORT_ORDER, SORT_NULLS],
            Self::Reverse => &[REVERSE],
        }
    }

    pub(crate) fn for_call(
        name: &str,
        binding: Option<&crate::ast::FunctionBinding>,
    ) -> Option<Self> {
        if matches!(
            binding.and_then(|binding| binding.dispatch.as_ref()),
            Some(crate::ast::FunctionDispatch::ArraySortJSON)
        ) {
            return Some(Self::Sort);
        }
        const ALL: [ArrayTransform; 2] = [ArrayTransform::Sort, ArrayTransform::Reverse];
        super::operation_for_call(
            name,
            binding,
            |oid| {
                ALL.into_iter()
                    .find(|kind| kind.entries().iter().any(|entry| entry.oid == oid))
            },
            |name| {
                super::lookup_catalog_name(name, |local| {
                    ALL.into_iter()
                        .find(|kind| kind.entries().iter().any(|entry| entry.name == local))
                })
            },
        )
    }
    pub(crate) fn signature(self, arity: usize) -> Option<&'static BuiltinRoutineCatalogEntry> {
        self.entries()
            .iter()
            .find(|entry| entry.argument_types.len() == arity)
    }
}
