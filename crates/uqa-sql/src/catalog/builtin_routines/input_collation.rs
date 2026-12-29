//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Input collation selection for built-ins without a dedicated syntax operation.

use super::{
    arrays, bootstrap_routines_named, clock_and_case, lookup_catalog_name, operation_for_call,
    operator_support, regular_expressions, scalar, scalar_signatures, standard, with_catalog_name,
    BuiltinRoutineCatalogEntry,
};
use crate::{ast::FunctionBinding, SQLError};
use uqa_core::memory::ProductionControl;

/// Built-ins whose analysis must retain the merged input even without a
/// fixed signature. The regular expression group includes set-returning calls.
const BY_NAME: &[BuiltinRoutineCatalogEntry] = &[
    operator_support::STARTS_WITH,
    clock_and_case::REPLACE,
    scalar_signatures::STRPOS,
    scalar_signatures::SPLIT_PART,
    arrays::STRING_TO_ARRAY,
    arrays::STRING_TO_ARRAY_NULL,
    standard::POSITION_TEXT_TEXT.entry,
];

/// Case conversion captures its input through the selected signature.
/// Range bounds of the same name have no collatable input.
const CASE_CONVERSIONS: &[BuiltinRoutineCatalogEntry] = &[
    clock_and_case::LOWER,
    clock_and_case::UPPER,
    clock_and_case::INITCAP,
    scalar::CASEFOLD,
];

fn by_name() -> impl Iterator<Item = &'static BuiltinRoutineCatalogEntry> {
    BY_NAME.iter().chain(regular_expressions::ROUTINES)
}

fn reads_collation(oid: i64) -> bool {
    CASE_CONVERSIONS
        .iter()
        .chain(by_name())
        .any(|entry| entry.oid == oid)
}

pub(crate) fn binds_input_collation(
    name: &str,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    Ok(with_catalog_name(name, control, |local| {
        Ok(Some(by_name().any(|entry| entry.name == local)))
    })?
    .unwrap_or(false))
}

pub(crate) fn stored_input_collation(name: &str, binding: Option<&FunctionBinding>) -> bool {
    operation_for_call(
        name,
        binding,
        |oid| Some(reads_collation(oid)),
        |identity| {
            lookup_catalog_name(identity, |local| {
                // With no signature, only a name whose overloads agree is conclusive.
                let declarations = bootstrap_routines_named(local);
                Some(
                    !declarations.is_empty()
                        && declarations.iter().all(|entry| reads_collation(entry.oid)),
                )
            })
        },
    )
    .unwrap_or(false)
}
