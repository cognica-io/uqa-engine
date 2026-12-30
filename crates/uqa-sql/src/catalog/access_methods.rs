//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The access methods of `pg_am`: `PostgreSQL` 18's own table and index methods, and the vector index methods the engine adds.

use super::builtin_routines::BuiltinRoutineCatalogEntry;

pub(crate) const INDEX_BUILD_PHASE_NAME: BuiltinRoutineCatalogEntry = BuiltinRoutineCatalogEntry {
    oid: 676,
    name: "pg_indexam_progress_phasename",
    kind: "f",
    strict: true,
    volatility: "i",
    parallel: "s",
    leakproof: false,
    return_type: crate::catalog::operators::OperandType::Text as i64,
    argument_types: &[
        crate::catalog::operators::OperandType::Oid as i64,
        crate::catalog::operators::OperandType::Int8 as i64,
    ],
    argument_names: &[],
    default_arguments: 0,
    argument_defaults: None,
    source: "pg_indexam_progress_phasename",
};

/// The type of an access method (`pg_am.amtype`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum AccessMethodKind {
    Table,
    Index,
}

/// The identity of a row in `pg_am`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessMethodOID(pub u32);

impl AccessMethodOID {
    pub fn resolve(self) -> Option<&'static AccessMethod> {
        ACCESS_METHODS.iter().find(|method| method.oid == self)
    }
}

/// The identity of an access method's handler in `pg_proc`.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct HandlerRoutineOID(pub u32);

/// A build step reported by an index access method. Each handler assigns its own phase numbers.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum IndexBuildStep {
    Initialize,
    ScanTable,
    SortLiveTuples,
    SortDeadTuples,
    LoadTree,
    SortWorkerTuples,
    MergeWorkerTuples,
    SortTuples,
    MergeTuples,
}

impl IndexBuildStep {
    pub const fn name(self) -> &'static str {
        match self {
            Self::Initialize => "initializing",
            Self::ScanTable => "scanning table",
            Self::SortLiveTuples => "sorting live tuples",
            Self::SortDeadTuples => "sorting dead tuples",
            Self::LoadTree => "loading tuples in tree",
            Self::SortWorkerTuples => "sorting tuples (workers)",
            Self::MergeWorkerTuples => "merging tuples (workers)",
            Self::SortTuples => "sorting tuples",
            Self::MergeTuples => "merging tuples",
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct AccessMethod {
    pub oid: AccessMethodOID,
    pub name: &'static str,
    pub handler_oid: HandlerRoutineOID,
    pub handler_name: &'static str,
    pub kind: AccessMethodKind,
}

struct IndexHandler {
    unique: bool,
    clusterable: bool,
    build_steps: &'static [IndexBuildStep],
}

impl AccessMethod {
    fn index_handler(self) -> IndexHandler {
        use IndexBuildStep as Step;
        match self.handler_oid {
            oid if oid == BTREE.handler_oid => IndexHandler {
                unique: true,
                clusterable: true,
                build_steps: &[
                    Step::Initialize,
                    Step::ScanTable,
                    Step::SortLiveTuples,
                    Step::SortDeadTuples,
                    Step::LoadTree,
                ],
            },
            oid if oid == GIN.handler_oid => IndexHandler {
                unique: false,
                clusterable: false,
                build_steps: &[
                    Step::Initialize,
                    Step::ScanTable,
                    Step::SortWorkerTuples,
                    Step::MergeWorkerTuples,
                    Step::SortTuples,
                    Step::MergeTuples,
                ],
            },
            _ => IndexHandler {
                unique: false,
                clusterable: false,
                build_steps: &[],
            },
        }
    }

    pub fn supports_clustering(self) -> bool {
        self.index_handler().clusterable
    }

    pub fn supports_unique_indexes(self) -> bool {
        self.index_handler().unique
    }

    /// These methods own the physical vector index of each indexed field.
    pub fn indexes_vector_fields(self) -> bool {
        matches!(self, IVF | HNSW | DISKANN)
    }

    /// Concurrent replacement requires an independent writer while the original index is live.
    /// Vector fields expose a single writer shared by every query against that column.
    pub fn supports_concurrent_replacement(self) -> bool {
        !self.indexes_vector_fields()
    }

    /// One-based subphase numbers are local to the selected access method's handler.
    pub fn build_steps(self) -> &'static [IndexBuildStep] {
        self.index_handler().build_steps
    }

    pub fn build_step_number(self, step: IndexBuildStep) -> Option<i64> {
        self.build_steps()
            .iter()
            .position(|&item| item == step)
            .map(|i| i as i64 + 1)
    }
}

/// `PostgreSQL` passes the `int8` argument to the handler through an `int32` Datum accessor.
pub fn index_build_phase_name(oid: u32, phase: i64) -> Option<&'static str> {
    let method = AccessMethodOID(oid).resolve()?;
    let step = usize::try_from((phase as i32).checked_sub(1)?).ok()?;
    method.build_steps().get(step).map(|step| step.name())
}

pub const HEAP: AccessMethod = AccessMethod {
    oid: AccessMethodOID(2),
    name: "heap",
    handler_oid: HandlerRoutineOID(3),
    handler_name: "heap_tableam_handler",
    kind: AccessMethodKind::Table,
};

const fn index(
    oid: AccessMethodOID,
    name: &'static str,
    handler_oid: HandlerRoutineOID,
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
    AccessMethodOID(403),
    "btree",
    HandlerRoutineOID(330),
    "bthandler",
);

pub const HASH: AccessMethod = index(
    AccessMethodOID(405),
    "hash",
    HandlerRoutineOID(331),
    "hashhandler",
);

pub const GIST: AccessMethod = index(
    AccessMethodOID(783),
    "gist",
    HandlerRoutineOID(332),
    "gisthandler",
);

pub const GIN: AccessMethod = index(
    AccessMethodOID(2742),
    "gin",
    HandlerRoutineOID(333),
    "ginhandler",
);

/// The three native vector methods and their handlers have fixed bootstrap OIDs below the user allocation range.
pub const IVF: AccessMethod = index(
    AccessMethodOID(16_000),
    "ivf",
    HandlerRoutineOID(16_003),
    "ivfhandler",
);

pub const HNSW: AccessMethod = index(
    AccessMethodOID(16_001),
    "hnsw",
    HandlerRoutineOID(16_004),
    "hnswhandler",
);

pub const DISKANN: AccessMethod = index(
    AccessMethodOID(16_002),
    "diskann",
    HandlerRoutineOID(16_005),
    "diskannhandler",
);

pub const BRIN: AccessMethod = index(
    AccessMethodOID(3580),
    "brin",
    HandlerRoutineOID(335),
    "brinhandler",
);
pub const SPGIST: AccessMethod = index(
    AccessMethodOID(4000),
    "spgist",
    HandlerRoutineOID(334),
    "spghandler",
);

pub const ACCESS_METHODS: &[AccessMethod] = &[
    HEAP, BTREE, HASH, GIST, GIN, BRIN, SPGIST, IVF, HNSW, DISKANN,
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
pub fn table_access_method(name: &str) -> Result<Option<AccessMethodOID>, crate::SQLError> {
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
    use crate::catalog::index::operator_families::declared::IndexSupport;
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
        let support = IndexSupport::default();
        for family in support.families() {
            assert!(methods.contains(&family.method));
            assert_eq!(families.insert(family.oid, family.method), None);
        }
        let mut classes = BTreeSet::new();
        for class in support.classes() {
            assert!(classes.insert(class.identity.oid));
            assert_eq!(
                families.get(&class.family),
                Some(&class.identity.method),
                "operator class {}",
                class.identity.name
            );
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
