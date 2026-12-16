//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Publish routine revisions and maintain overload order when their declared inputs change.

use super::RoutineMutationContext;
use uqa_sql::{expr::composites::constants::CompositeConstantChange, SQLError};

pub fn rewrite_composite_constants(
    context: &RoutineMutationContext<'_>,
    change: &CompositeConstantChange<'_>,
) -> Result<(), SQLError> {
    rewrite(context, |routine| {
        let Some((definition, body)) = routine.rewritten_composite_constants(change)? else {
            return Ok(None);
        };
        Ok(Some(if change.rename.is_some() {
            uqa_sql::routines::SQLUserFunction::new(definition, body).shared()
        } else {
            super::revision::replacement(definition, body)?
        }))
    })
}

pub(crate) fn complete_shell_signatures(
    context: &RoutineMutationContext<'_>,
    oid: u32,
    kind: uqa_sql::ast::UserTypeKind,
) -> Result<(), SQLError> {
    use uqa_sql::ast::{UserTypeIdentity, UserTypeKind};
    let shell = UserTypeIdentity::scalar_name(UserTypeKind::Shell, oid);
    let completed = UserTypeIdentity::scalar_name(kind, oid);
    rewrite(context, |routine| {
        if !routine.def.signature_type_names().any(|name| name == shell) {
            return Ok(None);
        }
        let mut definition = routine.def.clone();
        for name in definition.signature_type_names_mut() {
            if *name == shell {
                name.clone_from(&completed);
            }
        }
        super::revision::replacement(definition, routine.body.clone()).map(Some)
    })
}

fn rewrite(
    context: &RoutineMutationContext<'_>,
    transform: impl Fn(
        &uqa_sql::routines::SQLUserFunction,
    ) -> Result<Option<uqa_sql::routines::SQLRoutine>, SQLError>,
) -> Result<(), SQLError> {
    let before = context.registry.routine_snapshot();
    let mut next = before.clone();
    let mut changed = false;
    for (name, overloads) in &before {
        let mut replacements = None;
        for (index, routine) in overloads.iter().enumerate() {
            let Some(replacement) = transform(routine)? else {
                continue;
            };
            replacements.get_or_insert_with(|| overloads.clone())[index] = replacement;
        }
        if let Some(mut replacements) = replacements {
            replacements
                .sort_by(|a, b| uqa_sql::routines::compare_routine_overloads(&a.def, &b.def));
            next.insert(name.clone(), replacements)?;
            changed = true;
        }
    }
    if changed {
        context.publication.persist_routine_definitions(&next)?;
        super::publication::record_changes(context.changes, &before, &next);
        **context.registry.routines_write() = next;
        context.changes.catalog_registry_changed();
    }
    Ok(())
}
