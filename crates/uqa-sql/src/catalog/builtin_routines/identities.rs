//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The immutable identities exposed by `pg_proc`, without constructing catalog rows.

use super::PG18_BUILTIN_ROUTINE_GROUPS;
use crate::ast::{FunctionBinding, FunctionDispatch};
use crate::catalog::{lock_observation::LockObservation, operators::OperandType};

pub use crate::catalog::security::builtin_routines::BuiltinRoutineIdentity;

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

/// Restore the selected bootstrap overload from a binding that predates its typed operation.
pub(crate) fn stored_backend_dispatch(binding: &FunctionBinding) -> Option<FunctionDispatch> {
    if !binding.builtin || binding.object_id.is_some() || binding.resolution_error.is_some() {
        return None;
    }
    let (dispatch, types) = if let Some(operation) = LockObservation::lookup(&binding.name) {
        (
            FunctionDispatch::LockObservation(operation),
            operation.identity().argument_types,
        )
    } else {
        let function = super::BackendFunction::lookup(&binding.name)?;
        (
            FunctionDispatch::Backend(function),
            function.entry().argument_types,
        )
    };
    if types.len() != binding.argument_types.len() {
        return None;
    }
    types
        .iter()
        .zip(&binding.argument_types)
        .all(|(&oid, stored)| {
            u32::try_from(oid)
                .ok()
                .and_then(OperandType::from_oid)
                .is_some_and(|ty| ty.catalog_name().eq_ignore_ascii_case(stored))
        })
        .then_some(dispatch)
}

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
