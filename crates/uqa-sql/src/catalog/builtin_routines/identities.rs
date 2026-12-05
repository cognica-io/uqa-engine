//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The immutable identities exposed by `pg_proc`, without constructing catalog rows.

use super::PG18_BUILTIN_ROUTINE_GROUPS;

pub use crate::catalog::security::builtin_routines::BuiltinRoutineIdentity;

impl super::BuiltinRoutineCatalogEntry {
    fn identity(&self) -> BuiltinRoutineIdentity {
        BuiltinRoutineIdentity {
            oid: u32::try_from(self.oid).expect("builtin catalog OID"),
            name: self.name,
            kind: self.kind.chars().next().expect("builtin routine kind"),
            argument_types: self.argument_types,
        }
    }
}

fn additional_identities() -> impl Iterator<Item = BuiltinRoutineIdentity> {
    super::native_foreign_handlers()
        .map(|routine| routine.identity())
        .chain(crate::registry::registered_names_iter().map(|name| {
            BuiltinRoutineIdentity {
                oid: u32::try_from(crate::catalog::oids::stable_oid("proc", name))
                    .expect("registered routine OID"),
                name,
                kind: 'f',
                argument_types: &[],
            }
        }))
}

pub fn builtin_routine_identities() -> impl Iterator<Item = BuiltinRoutineIdentity> {
    PG18_BUILTIN_ROUTINE_GROUPS
        .iter()
        .copied()
        .flatten()
        .map(super::BuiltinRoutineCatalogEntry::identity)
        .chain(additional_identities())
}

pub fn builtin_routine_identity(oid: u32) -> Option<BuiltinRoutineIdentity> {
    super::bootstrap_routine_by_oid(i64::from(oid))
        .map(super::BuiltinRoutineCatalogEntry::identity)
        .or_else(|| additional_identities().find(|routine| routine.oid == oid))
}
