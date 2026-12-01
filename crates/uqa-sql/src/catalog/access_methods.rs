//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The access methods of `pg_am`: `PostgreSQL` 18's own table and index methods, and the vector index methods the engine adds.

/// The type of an access method (`pg_am.amtype`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessMethodKind {
    Table,
    Index,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessMethod {
    pub oid: u32,
    pub name: &'static str,
    pub handler_oid: u32,
    pub handler_name: &'static str,
    pub kind: AccessMethodKind,
}

pub const HEAP: AccessMethod = AccessMethod {
    oid: 2,
    name: "heap",
    handler_oid: 3,
    handler_name: "heap_tableam_handler",
    kind: AccessMethodKind::Table,
};

const fn index(
    oid: u32,
    name: &'static str,
    handler_oid: u32,
    handler_name: &'static str,
) -> AccessMethod {
    AccessMethod {
        oid,
        name,
        handler_oid,
        handler_name,
        kind: AccessMethodKind::Index,
    }
}

pub const BTREE: AccessMethod = index(403, "btree", 330, "bthandler");

/// The three native vector methods and their handlers have fixed bootstrap OIDs below the user allocation range.
pub const ACCESS_METHODS: &[AccessMethod] = &[
    HEAP,
    BTREE,
    index(405, "hash", 331, "hashhandler"),
    index(783, "gist", 332, "gisthandler"),
    index(2742, "gin", 333, "ginhandler"),
    index(3580, "brin", 335, "brinhandler"),
    index(4000, "spgist", 334, "spghandler"),
    index(16_000, "ivf", 16_003, "ivfhandler"),
    index(16_001, "hnsw", 16_004, "hnswhandler"),
    index(16_002, "diskann", 16_005, "diskannhandler"),
];

/// The type of the access method `name`, which names one exactly, or `None` when no access method has that name.
pub fn access_method_kind(name: &str) -> Option<AccessMethodKind> {
    ACCESS_METHODS
        .iter()
        .find(|method| method.name == name)
        .map(|method| method.kind)
}

/// Stored index definitions with an omitted method use the default B-tree method.
pub fn index_access_method_oid(name: &str) -> i64 {
    let name = if name.is_empty() { "btree" } else { name };
    ACCESS_METHODS
        .iter()
        .find(|method| {
            method.kind == AccessMethodKind::Index && method.name.eq_ignore_ascii_case(name)
        })
        .map_or(0, |method| i64::from(method.oid))
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::catalog::index::{
        operator_classes::builtin_operator_classes, operator_families::OPERATOR_FAMILIES,
    };
    use std::collections::{BTreeMap, BTreeSet};

    #[test]
    fn operator_catalog_identities_link_every_class_and_family() {
        let mut methods = BTreeSet::new();
        let mut handlers = BTreeSet::new();
        for method in ACCESS_METHODS {
            assert!(methods.insert(method.oid));
            assert!(handlers.insert(method.handler_oid));
            assert!(method.oid < crate::catalog::oids::FIRST_NORMAL_OBJECT_ID);
            assert!(method.handler_oid < crate::catalog::oids::FIRST_NORMAL_OBJECT_ID);
            assert_eq!(access_method_kind(method.name), Some(method.kind));
            if method.kind == AccessMethodKind::Index {
                assert_eq!(index_access_method_oid(method.name), i64::from(method.oid));
            }
        }
        let mut families = BTreeMap::new();
        for family in OPERATOR_FAMILIES {
            assert!(methods.contains(&family.method));
            assert_eq!(families.insert(family.oid, family.method), None);
        }
        for class in builtin_operator_classes() {
            assert_eq!(families.get(&class.family), Some(&class.method));
        }
        assert_eq!(
            index_access_method_oid(""),
            index_access_method_oid("BTREE")
        );
        assert_eq!(index_access_method_oid("heap"), 0);
        assert_eq!(index_access_method_oid("unknown"), 0);
        assert_eq!(access_method_kind("BTREE"), None);
    }
}
