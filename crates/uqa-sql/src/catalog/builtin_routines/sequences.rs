//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Sequence operations and their `PostgreSQL` procedure signatures.

use super::BuiltinRoutineCatalogEntry;
use crate::ast::FunctionBinding;

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SequenceFunction {
    Next,
    Current,
    Last,
    Set,
}

impl SequenceFunction {
    const SIGNATURES: [(Self, BuiltinRoutineCatalogEntry); 5] = [
        (Self::Next, NEXTVAL),
        (Self::Current, CURRVAL),
        (Self::Last, LASTVAL),
        (Self::Set, SETVAL),
        (Self::Set, SETVAL_CALLED),
    ];

    pub fn by_oid(oid: i64) -> Option<Self> {
        Self::SIGNATURES
            .iter()
            .find(|(_, entry)| entry.oid == oid)
            .map(|(operation, _)| *operation)
    }

    /// Resolve a written catalog name for a call that has not been bound or for a legacy builtin without a stored OID.
    pub fn lookup(name: &str) -> Option<Self> {
        super::lookup_catalog_name(name, |local| {
            Self::SIGNATURES
                .iter()
                .find(|(_, entry)| entry.name == local)
                .map(|(operation, _)| *operation)
        })
    }

    pub fn for_call(name: &str, binding: Option<&FunctionBinding>) -> Option<Self> {
        match binding {
            Some(binding)
                if !binding.builtin
                    || binding.object_id.is_some()
                    || binding.resolution_error.is_some() =>
            {
                None
            }
            Some(binding) => match binding.builtin_oid {
                Some(oid) => Self::by_oid(i64::from(oid.get())),
                None if binding.dispatch.is_none() => Self::lookup(&binding.name),
                None => None,
            },
            None => Self::lookup(name),
        }
    }

    pub fn references_sequence(name: &str, binding: Option<&FunctionBinding>) -> bool {
        Self::for_call(name, binding).is_some_and(|operation| operation != Self::Last)
    }

    pub(crate) fn signature(self, arity: usize) -> Option<&'static BuiltinRoutineCatalogEntry> {
        self.signatures()
            .find(|entry| entry.argument_types.len() == arity)
    }

    pub(crate) fn signatures(self) -> impl Iterator<Item = &'static BuiltinRoutineCatalogEntry> {
        Self::SIGNATURES
            .iter()
            .filter_map(move |(operation, entry)| (*operation == self).then_some(entry))
    }
}

pub(crate) const NEXTVAL: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 1574,
    name: "nextval",
    kind: "f",
    strict: true,
    volatility: "v",
    parallel: "u",
    leakproof: false,
    return_type: 20,
    argument_types: &[2205],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "nextval_oid",
};

pub(super) const CURRVAL: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 1575,
    name: "currval",
    kind: "f",
    strict: true,
    volatility: "v",
    parallel: "u",
    leakproof: false,
    return_type: 20,
    argument_types: &[2205],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "currval_oid",
};

pub(super) const LASTVAL: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 2559,
    name: "lastval",
    kind: "f",
    strict: true,
    volatility: "v",
    parallel: "u",
    leakproof: false,
    return_type: 20,
    argument_types: &[],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "lastval",
};

pub(super) const SETVAL: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 1576,
    name: "setval",
    kind: "f",
    strict: true,
    volatility: "v",
    parallel: "u",
    leakproof: false,
    return_type: 20,
    argument_types: &[2205, 20],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "setval_oid",
};

pub(super) const SETVAL_CALLED: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 1765,
    name: "setval",
    kind: "f",
    strict: true,
    volatility: "v",
    parallel: "u",
    leakproof: false,
    return_type: 20,
    argument_types: &[2205, 20, 16],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "setval3_oid",
};

pub const ROUTINES: &[BuiltinRoutineCatalogEntry] = &[
    BuiltinRoutineCatalogEntry {
        oid: 3078,
        name: "pg_sequence_parameters",
        kind: "f",
        strict: true,
        volatility: "s",
        parallel: "s",
        leakproof: false,
        return_type: 2249,
        argument_types: &[26],
        argument_names: &[
            "sequence_oid",
            "start_value",
            "minimum_value",
            "maximum_value",
            "increment",
            "cycle_option",
            "cache_size",
            "data_type",
        ],
        default_arguments: 0,
        argument_defaults: None,
        source: "pg_sequence_parameters",
    },
    BuiltinRoutineCatalogEntry {
        oid: 4032,
        name: "pg_sequence_last_value",
        kind: "f",
        strict: true,
        volatility: "v",
        parallel: "u",
        leakproof: false,
        return_type: 20,
        argument_types: &[2205],
        argument_names: &[],
        default_arguments: 0,
        argument_defaults: None,
        source: "pg_sequence_last_value",
    },
    BuiltinRoutineCatalogEntry {
        oid: 6427,
        name: "pg_get_sequence_data",
        kind: "f",
        strict: true,
        volatility: "v",
        parallel: "u",
        leakproof: false,
        return_type: 2249,
        argument_types: &[2205],
        argument_names: &["sequence_oid", "last_value", "is_called"],
        default_arguments: 0,
        argument_defaults: None,
        source: "pg_get_sequence_data",
    },
];
