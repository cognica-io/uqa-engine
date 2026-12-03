//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in wait definitions reported by `PostgreSQL` 18.4's `pg_get_wait_events()`, in enumeration order.

use super::security::builtin_routines::BuiltinRoutineIdentity;
use crate::ColumnType;

pub const ROUTINE: BuiltinRoutineIdentity = BuiltinRoutineIdentity {
    oid: 6318,
    name: "pg_get_wait_events",
    kind: 'f',
    argument_types: &[],
};

pub const NAMES: [&str; 3] = ["type", "name", "description"];
pub const TYPES: [ColumnType; 3] = [ColumnType::Text, ColumnType::Text, ColumnType::Text];

pub fn definitions() -> impl Iterator<Item = [&'static str; 3]> {
    include_str!("wait_events/definitions.tsv")
        .lines()
        .filter(|line| !line.starts_with('#'))
        .map(|line| {
            let mut fields = line.splitn(3, '\t');
            std::array::from_fn(|_| fields.next().expect("three wait-event fields"))
        })
}
