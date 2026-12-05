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

/// The identity of a row in `pg_am`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessMethodOid(pub u32);

/// The identity of an access method's handler in `pg_proc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandlerRoutineOid(pub u32);

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessMethod {
    pub oid: AccessMethodOid,
    pub name: &'static str,
    pub handler_oid: HandlerRoutineOid,
    pub handler_name: &'static str,
    pub kind: AccessMethodKind,
}

pub const HEAP: AccessMethod = AccessMethod {
    oid: AccessMethodOid(2),
    name: "heap",
    handler_oid: HandlerRoutineOid(3),
    handler_name: "heap_tableam_handler",
    kind: AccessMethodKind::Table,
};

const fn index(
    oid: AccessMethodOid,
    name: &'static str,
    handler_oid: HandlerRoutineOid,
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

pub const BTREE: AccessMethod = index(
    AccessMethodOid(403),
    "btree",
    HandlerRoutineOid(330),
    "bthandler",
);

pub const GIST: AccessMethod = index(
    AccessMethodOid(783),
    "gist",
    HandlerRoutineOid(332),
    "gisthandler",
);

/// The three native vector methods and their handlers have fixed bootstrap OIDs below the user allocation range.
pub const ACCESS_METHODS: &[AccessMethod] = &[
    HEAP,
    BTREE,
    index(
        AccessMethodOid(405),
        "hash",
        HandlerRoutineOid(331),
        "hashhandler",
    ),
    GIST,
    index(
        AccessMethodOid(2742),
        "gin",
        HandlerRoutineOid(333),
        "ginhandler",
    ),
    index(
        AccessMethodOid(3580),
        "brin",
        HandlerRoutineOid(335),
        "brinhandler",
    ),
    index(
        AccessMethodOid(4000),
        "spgist",
        HandlerRoutineOid(334),
        "spghandler",
    ),
    index(
        AccessMethodOid(16_000),
        "ivf",
        HandlerRoutineOid(16_003),
        "ivfhandler",
    ),
    index(
        AccessMethodOid(16_001),
        "hnsw",
        HandlerRoutineOid(16_004),
        "hnswhandler",
    ),
    index(
        AccessMethodOid(16_002),
        "diskann",
        HandlerRoutineOid(16_005),
        "diskannhandler",
    ),
];

fn access_method(name: &str) -> Option<AccessMethod> {
    ACCESS_METHODS
        .iter()
        .copied()
        .find(|method| method.name == name)
}

/// The type of the access method `name`, which names one exactly, or `None` when no access method has that name.
pub fn access_method_kind(name: &str) -> Option<AccessMethodKind> {
    access_method(name).map(|method| method.kind)
}

/// Look up a table access method. DDL and configuration settings share the method-type diagnostic and report absent names in their own context.
pub fn table_access_method(name: &str) -> Result<Option<AccessMethodOid>, crate::SQLError> {
    match access_method(name) {
        Some(method) if method.kind == AccessMethodKind::Table => Ok(Some(method.oid)),
        Some(_) => Err(crate::SQLError::Routine {
            sqlstate: "55000".into(),
            message: format!("access method \"{name}\" is not of type TABLE"),
        }),
        None => Ok(None),
    }
}

/// Resolve the method of a `CREATE INDEX` statement in `pg_am` before asking its handler for index capabilities.
pub(crate) fn resolve_index_method(name: &str) -> Result<AccessMethod, crate::SQLError> {
    if name.is_empty() {
        return Ok(BTREE);
    }
    let method = access_method(name).ok_or_else(|| crate::SQLError::Routine {
        sqlstate: "42704".into(),
        message: format!("access method \"{name}\" does not exist"),
    })?;
    if method.kind != AccessMethodKind::Index {
        return Err(crate::SQLError::Routine {
            sqlstate: "XX000".into(),
            message: format!(
                "index access method handler function {} did not return an IndexAmRoutine struct",
                method.handler_oid.0
            ),
        });
    }
    Ok(method)
}

/// Stored index definitions with an omitted method use the default B-tree method.
pub fn stored_index_method(name: &str) -> Option<&'static AccessMethod> {
    if name.is_empty() {
        return Some(&BTREE);
    }
    ACCESS_METHODS.iter().find(|method| {
        method.kind == AccessMethodKind::Index && method.name.eq_ignore_ascii_case(name)
    })
}

pub fn index_access_method_oid(name: &str) -> i64 {
    stored_index_method(name).map_or(0, |method| i64::from(method.oid.0))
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
            assert!(methods.insert(method.oid.0));
            assert!(handlers.insert(method.handler_oid.0));
            assert!(method.oid.0 < crate::catalog::oids::FIRST_NORMAL_OBJECT_ID);
            assert!(method.handler_oid.0 < crate::catalog::oids::FIRST_NORMAL_OBJECT_ID);
            assert_eq!(access_method_kind(method.name), Some(method.kind));
            if method.kind == AccessMethodKind::Index {
                assert_eq!(
                    index_access_method_oid(method.name),
                    i64::from(method.oid.0)
                );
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
