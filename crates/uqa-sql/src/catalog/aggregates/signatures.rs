//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in aggregate procedures from the `PostgreSQL` 18.4 bootstrap catalog.

use crate::catalog::builtin_routines::BuiltinRoutineCatalogEntry;

#[derive(Clone, Copy)]
pub(in crate::catalog) struct Procedure {
    entry: BuiltinRoutineCatalogEntry,
    pub(super) operation: Option<super::AggregateOperation>,
    pub(in crate::catalog) variadic_type: i64,
    pub(in crate::catalog) all_argument_types: Option<&'static [i64]>,
    pub(in crate::catalog) argument_modes: Option<&'static [&'static str]>,
}

impl Procedure {
    pub(in crate::catalog) const fn entry(self) -> BuiltinRoutineCatalogEntry {
        self.entry
    }
}

pub(in crate::catalog) const PROCEDURES: &[Procedure] =
    include!(concat!(env!("OUT_DIR"), "/pg18_aggregate_procedures.rs"));

/// Read the parameter metadata of the selected aggregate in OID order.
pub(in crate::catalog) const fn by_oid(oid: i64) -> Option<&'static Procedure> {
    let mut left = 0;
    let mut right = PROCEDURES.len();
    while left < right {
        let middle = left + (right - left) / 2;
        let row = &PROCEDURES[middle];
        if row.entry.oid == oid {
            return Some(row);
        }
        if row.entry.oid < oid {
            left = middle + 1;
        } else {
            right = middle;
        }
    }
    None
}
