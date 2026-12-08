//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The immutable identities exposed by `pg_proc`, without constructing catalog rows.

use super::PG18_BUILTIN_ROUTINE_GROUPS;
use crate::ast::FunctionDispatch;
use crate::catalog::lock_observation::LockObservation;

pub use crate::catalog::security::builtin_routines::BuiltinRoutineIdentity;

/// Resolve a declared signature at a catalog boundary, including the input of older stored calls.
pub fn declaration_oid(
    name: &str,
    types: &[String],
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<u32>, crate::SQLError> {
    control.check()?;
    let Some(local) = local_catalog_name(name) else {
        return Ok(None);
    };
    for entry in super::bootstrap_routines_named(local) {
        if entry.argument_types.len() != types.len() {
            continue;
        }
        let mut matches = true;
        for (name, expected) in types.iter().zip(entry.argument_types) {
            if crate::catalog::type_metadata::routine_type_oid_with_control(name, control)?
                != *expected
            {
                matches = false;
                break;
            }
        }
        if matches {
            return Ok(Some(entry.identity().oid));
        }
    }
    Ok(if types.is_empty() {
        named_routine_oid(name)
    } else {
        None
    })
}

/// A registry call selected by name has its published registry identity.
pub(crate) fn named_routine_oid(name: &str) -> Option<u32> {
    let local = local_catalog_name(name)?;
    additional_identities()
        .find(|routine| routine.name == local)
        .map(|routine| routine.oid)
}

pub(crate) fn local_catalog_name(name: &str) -> Option<&str> {
    match name.split_once('.') {
        Some((schema, local)) if schema.eq_ignore_ascii_case("pg_catalog") => Some(local),
        Some(_) => None,
        None => Some(name),
    }
}

pub(crate) fn backend_dispatch(oid: i64) -> Option<FunctionDispatch> {
    LockObservation::by_oid(oid)
        .map(FunctionDispatch::LockObservation)
        .or_else(|| super::BackendFunction::by_oid(oid).map(FunctionDispatch::Backend))
}

impl super::BuiltinRoutineCatalogEntry {
    pub(crate) fn identity(&self) -> BuiltinRoutineIdentity {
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
