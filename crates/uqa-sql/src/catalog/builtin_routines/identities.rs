//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The immutable identities exposed by `pg_proc`, without constructing catalog rows.

use super::PG18_BUILTIN_ROUTINE_GROUPS;
use crate::ast::FunctionDispatch;
use crate::catalog::lock_observation::LockObservation;
use uqa_core::memory::ProductionControl;

pub use crate::catalog::security::builtin_routines::BuiltinRoutineIdentity;

/// Resolve a declared signature at a catalog boundary, including the input of older stored calls.
pub fn declaration_oid(
    name: &str,
    types: &[String],
    control: &ProductionControl<'_>,
) -> Result<Option<u32>, crate::SQLError> {
    with_catalog_name(name, control, |local| signature_oid(local, types, control))
}

fn signature_oid(
    local: &str,
    types: &[String],
    control: &ProductionControl<'_>,
) -> Result<Option<u32>, crate::SQLError> {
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
        additional_routine_oid(local)
    } else {
        None
    })
}

/// A registry call selected by name has its published registry identity.
pub(crate) fn named_routine_oid(name: &str) -> Option<u32> {
    lookup_catalog_name(name, additional_routine_oid)
}

pub(crate) fn named_routine_oid_with_control(
    name: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<u32>, crate::SQLError> {
    with_catalog_name(name, control, |local| Ok(additional_routine_oid(local)))
}

fn additional_routine_oid(local: &str) -> Option<u32> {
    additional_identities()
        .find(|routine| routine.name == local)
        .map(|routine| routine.oid)
}

pub(crate) fn lookup_catalog_name<T>(
    name: &str,
    select: impl FnOnce(&str) -> Option<T>,
) -> Option<T> {
    with_catalog_name(name, &ProductionControl::uncontrolled(), |local| {
        Ok(select(local))
    })
    .expect("uncontrolled catalog name lookup")
}

fn with_catalog_name<T>(
    name: &str,
    control: &ProductionControl<'_>,
    select: impl FnOnce(&str) -> Result<Option<T>, crate::SQLError>,
) -> Result<Option<T>, crate::SQLError> {
    control.check()?;
    // A canonical catalog reference already borrows the same identifier that the SQL name scanner returns.
    let local = name.strip_prefix("pg_catalog.").unwrap_or(name);
    if !local.is_empty()
        && local.len() <= crate::catalog::name::MAX_BYTES
        && local
            .bytes()
            .all(|b| b.is_ascii_lowercase() || b.is_ascii_digit() || b == b'_')
    {
        return select(local);
    }
    let Some(parts) = crate::parse_regobject_name_with_control(name, control)? else {
        return Ok(None);
    };
    match parts.as_slice() {
        [local] => select(local),
        [schema, local] if schema == "pg_catalog" => select(local),
        _ => Ok(None),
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
