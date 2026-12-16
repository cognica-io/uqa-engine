//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The immutable identities exposed by `pg_proc`, without constructing catalog rows.

use super::PG18_BUILTIN_ROUTINE_GROUPS;
use crate::ast::FunctionDispatch;
use crate::catalog::record_function::CatalogRecord;
use std::num::NonZeroU32;
use uqa_core::memory::ProductionControl;

pub use crate::catalog::security::builtin_routines::BuiltinRoutineIdentity;

/// Resolve a declared signature at a catalog boundary, including the input of older stored calls.
pub fn declaration_oid(
    name: &str,
    types: &[String],
    control: &ProductionControl<'_>,
) -> Result<Option<NonZeroU32>, crate::SQLError> {
    with_catalog_name(name, control, |local| signature_oid(local, types, control))
}

fn signature_oid(
    local: &str,
    types: &[String],
    control: &ProductionControl<'_>,
) -> Result<Option<NonZeroU32>, crate::SQLError> {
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
            return Ok(Some(entry.identity().nonzero_oid()));
        }
    }
    Ok(if types.is_empty() {
        additional_routine_oid(local)
    } else {
        None
    })
}

/// A registry call selected by name has its published registry identity.
pub(crate) fn named_routine_oid(name: &str) -> Option<NonZeroU32> {
    lookup_catalog_name(name, additional_routine_oid)
}

pub(crate) fn named_routine_oid_with_control(
    name: &str,
    control: &ProductionControl<'_>,
) -> Result<Option<NonZeroU32>, crate::SQLError> {
    with_catalog_name(name, control, |local| Ok(additional_routine_oid(local)))
}

fn additional_routine_oid(local: &str) -> Option<NonZeroU32> {
    additional_identities()
        .find(|routine| routine.name == local)
        .map(BuiltinRoutineIdentity::nonzero_oid)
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

pub(crate) fn with_catalog_name<T>(
    name: &str,
    control: &ProductionControl<'_>,
    select: impl FnOnce(&str) -> Result<Option<T>, crate::SQLError>,
) -> Result<Option<T>, crate::SQLError> {
    control.check()?;
    // Built-in set and scalar classification also runs before overload binding. Keep ordinary identifiers allocation-free, including mixed-case and qualified lookup.
    if name.len() <= 2 * crate::catalog::name::MAX_BYTES + 1
        && !name
            .bytes()
            .any(|byte| byte == b'"' || byte.is_ascii_whitespace())
    {
        let local = match name.split_once('.') {
            Some((schema, local)) if schema.eq_ignore_ascii_case("pg_catalog") => local,
            Some(_) => return Ok(None),
            None => name,
        };
        if local.is_empty() || local.contains('.') {
            return Ok(None);
        }
        let local = crate::catalog::name::prefix(local, 0);
        if !local.bytes().any(|byte| byte.is_ascii_uppercase()) {
            return select(local);
        }
        let mut bytes = [0; crate::catalog::name::MAX_BYTES];
        let bytes = &mut bytes[..local.len()];
        bytes.copy_from_slice(local.as_bytes());
        let folded = std::str::from_utf8_mut(bytes).expect("borrowed UTF-8 identifier");
        folded.make_ascii_lowercase();
        return select(folded);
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

/// A persisted catalog identity is definitive. Name resolution is reserved
/// for input without an identity, including legacy declarations.
pub(crate) fn operation_for_call<T>(
    name: &str,
    binding: Option<&crate::ast::FunctionBinding>,
    by_oid: impl FnOnce(i64) -> Option<T>,
    lookup: impl FnOnce(&str) -> Option<T>,
) -> Option<T> {
    match binding {
        Some(binding)
            if !binding.builtin
                || binding.object_id.is_some()
                || binding.resolution_error.is_some() =>
        {
            None
        }
        Some(binding) => match binding.builtin_oid {
            Some(oid) => by_oid(i64::from(oid.get())),
            None if binding.dispatch.is_none() => lookup(&binding.name),
            None => None,
        },
        None => lookup(name),
    }
}

/// Return only the declaration selected by a stored OID. For unbound syntax
/// and legacy calls, collect the declarations in the resolved namespace.
pub(crate) fn bootstrap_candidates(
    name: &str,
    binding: Option<&crate::ast::FunctionBinding>,
    control: &ProductionControl<'_>,
) -> Result<&'static [&'static super::BuiltinRoutineCatalogEntry], crate::SQLError> {
    control.check()?;
    operation_for_call(
        name,
        binding,
        |oid| super::bootstrap_entry(oid).map(|entry| Ok(std::slice::from_ref(entry))),
        |identity| {
            Some(
                with_catalog_name(identity, control, |local| {
                    Ok(Some(super::bootstrap_routines_named(local)))
                })
                .map(Option::unwrap_or_default),
            )
        },
    )
    .unwrap_or(Ok(&[]))
}

pub(crate) fn fixed_procedure_dispatch(oid: i64) -> Option<FunctionDispatch> {
    CatalogRecord::by_oid(oid)
        .map(FunctionDispatch::CatalogRecord)
        .or_else(|| super::BackendFunction::by_oid(oid).map(FunctionDispatch::Backend))
        .or_else(|| {
            (oid == crate::catalog::access_methods::INDEX_BUILD_PHASE_NAME.oid)
                .then_some(FunctionDispatch::IndexBuildPhaseName)
        })
        .or_else(|| {
            crate::catalog::operators::procedure_oid(oid).map(FunctionDispatch::OperatorProcedure)
        })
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
