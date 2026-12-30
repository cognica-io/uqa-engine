//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL-callable comparisons and callbacks which require an access method's
//! internal arguments. Both contribute identities to the same AGE catalog.
mod value;
use super::{AGEBaseType, BuiltinRoutineCatalogEntry, LazyLock, AG_CATALOG_SCHEMA};
use super::{AGEFunction, AGEOperator};
use crate::catalog::{
    oids::relation_oid,
    operators::OperandType,
    type_metadata::{INTERNAL_OID, VOID_OID},
};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AGEIndexFunction {
    CompareGraphIDs,
    HashGraphID,
    CompareValues,
    HashValue,
    CompareGINKeys,
}

impl AGEIndexFunction {
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::CompareGraphIDs => "graphid_btree_cmp",
            Self::HashGraphID => "graphid_hash_cmp",
            Self::CompareValues => "agtype_btree_cmp",
            Self::HashValue => "agtype_hash_cmp",
            Self::CompareGINKeys => "gin_compare_agtype",
        }
    }

    pub(super) fn arguments(self) -> &'static [i64] {
        static VALUES: LazyLock<[i64; 2]> =
            LazyLock::new(|| [i64::from(AGEBaseType::Value.oid()); 2]);
        static IDS: LazyLock<[i64; 2]> =
            LazyLock::new(|| [i64::from(AGEBaseType::GraphID.oid()); 2]);
        match self {
            Self::CompareGraphIDs => &*IDS,
            Self::HashGraphID => &IDS[..1],
            Self::CompareValues => &*VALUES,
            Self::HashValue => &VALUES[..1],
            Self::CompareGINKeys => &[OperandType::Text as i64; 2],
        }
    }

    pub(super) const fn strict(self) -> bool {
        matches!(self, Self::CompareGraphIDs | Self::CompareGINKeys)
    }

    pub(super) const fn volatility(self) -> &'static str {
        match self {
            Self::HashGraphID | Self::HashValue => "s",
            _ => "i",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(crate) enum AGECallback {
    SortGraphIDs,
    Extract,
    Query,
    Consistent,
    TriConsistent,
}

impl AGECallback {
    const ALL: [Self; 5] = [
        Self::SortGraphIDs,
        Self::Extract,
        Self::Query,
        Self::Consistent,
        Self::TriConsistent,
    ];
    pub(crate) const fn name(self) -> &'static str {
        match self {
            Self::SortGraphIDs => "graphid_btree_sort",
            Self::Extract => "gin_extract_agtype",
            Self::Query => "gin_extract_agtype_query",
            Self::Consistent => "gin_consistent_agtype",
            Self::TriConsistent => "gin_triconsistent_agtype",
        }
    }

    pub(crate) const fn oid(self) -> i64 {
        relation_oid("proc", AG_CATALOG_SCHEMA, self.name())
    }

    const fn index(oid: i64) -> Option<usize> {
        let mut i = 0;
        while i < Self::ALL.len() {
            if Self::ALL[i].oid() == oid {
                return Some(i);
            }
            i += 1;
        }
        None
    }

    pub(crate) const fn by_oid(oid: i64) -> Option<Self> {
        match Self::index(oid) {
            Some(i) => Some(Self::ALL[i]),
            None => None,
        }
    }

    pub(super) fn entry_by_oid(oid: i64) -> Option<&'static BuiltinRoutineCatalogEntry> {
        Self::index(oid).map(|i| &Self::entries()[i])
    }

    pub(super) fn entries() -> &'static [BuiltinRoutineCatalogEntry] {
        static ENTRIES: LazyLock<[BuiltinRoutineCatalogEntry; AGECallback::ALL.len()]> =
            LazyLock::new(|| AGECallback::ALL.map(AGECallback::entry));
        &*ENTRIES
    }

    fn entry(self) -> BuiltinRoutineCatalogEntry {
        use OperandType::{Int2, Int4};
        const I: i64 = INTERNAL_OID;
        static EXTRACT: LazyLock<[i64; 5]> =
            LazyLock::new(|| [i64::from(AGEBaseType::Value.oid()), I, Int2 as i64, I, I]);
        static CHECK: LazyLock<[i64; 7]> = LazyLock::new(|| {
            [
                I,
                Int2 as i64,
                i64::from(AGEBaseType::Value.oid()),
                Int4 as i64,
                I,
                I,
                I,
            ]
        });
        let (argument_types, return_type): (&'static [i64], i64) = match self {
            Self::SortGraphIDs => (&[I], VOID_OID),
            Self::Extract => (&EXTRACT[..2], I),
            Self::Query => (&*EXTRACT, I),
            Self::Consistent => (&CHECK[..6], OperandType::Bool as i64),
            Self::TriConsistent => (&*CHECK, OperandType::Bool as i64),
        };
        BuiltinRoutineCatalogEntry {
            oid: self.oid(),
            name: self.name(),
            kind: "f",
            strict: true,
            volatility: "i",
            parallel: "s",
            leakproof: false,
            return_type,
            argument_types,
            argument_names: &[],
            default_arguments: 0,
            argument_defaults: None,
            source: self.name(),
        }
    }
}
