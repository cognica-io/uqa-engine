//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Verify operator identities, links and exact procedure signatures before publishing a catalog.

use super::{routine_links, CatalogWork, SQLError};
use crate::catalog::CatalogReadView;
use uqa_core::memory::{BudgetedMap, ProductionControl};
use uqa_sql::{
    catalog::operators::{
        builtin_operator,
        declared::{JOIN_ARGUMENTS, RESTRICTION_ARGUMENTS},
        OperandType,
    },
    routines::SQLRoutine,
};

pub(super) type Functions<'a> = BudgetedMap<u32, Option<&'a SQLRoutine>>;

fn invalid(oid: u32, detail: &str) -> SQLError {
    SQLError::Internal(format!("stored operator {oid} has invalid {detail}"))
}

pub(super) async fn collect(
    catalog: &CatalogReadView,
    functions: &mut Functions<'_>,
    control: &ProductionControl<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    let mut signatures = BudgetedMap::new(functions.budget());
    for (&oid, row) in catalog.snapshot().definitions.operators.durable_entries() {
        control.check()?;
        work.checkpoint().await?;
        row.validate(oid)?;
        let key = (row.namespace, row.symbol, row.arguments);
        if builtin_operator(oid).is_some() || signatures.insert(key, ())?.is_some() {
            return Err(invalid(oid, "identity or duplicate signature"));
        }
        for (other, expected) in [
            (row.links.commutator, row.arguments.reversed()),
            (row.links.negator, Some(row.arguments)),
        ] {
            let Some(other) = other else { continue };
            let other = catalog
                .operator_by_oid(other.get())
                .ok_or_else(|| invalid(oid, "link"))?;
            if !expected.is_some_and(|args| {
                args.left.map_or(0, std::num::NonZeroU32::get) == other.left
                    && args.right.get() == other.right
            }) {
                return Err(invalid(oid, "linked operator signature"));
            }
        }
        if let Some(body) = row.implementation {
            for id in [Some(body.function), body.restriction, body.join]
                .into_iter()
                .flatten()
            {
                functions.insert(id.get(), None)?;
            }
        }
    }
    Ok(())
}

pub(super) async fn validate(
    catalog: &CatalogReadView,
    functions: &Functions<'_>,
    control: &ProductionControl<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    for (&oid, row) in catalog.snapshot().definitions.operators.durable_entries() {
        control.check()?;
        work.checkpoint().await?;
        let Some(body) = row.implementation else {
            continue;
        };
        let arguments = row.arguments.procedure_types();
        let inputs = &arguments[usize::from(row.arguments.left.is_none())..];
        let estimate = OperandType::Float8 as i64;
        for (procedure, types, result) in [
            (Some(body.function), inputs, i64::from(body.result.get())),
            (body.restriction, &RESTRICTION_ARGUMENTS[..], estimate),
            (body.join, &JOIN_ARGUMENTS[..], estimate),
        ] {
            let Some(id) = procedure else { continue };
            let target = routine_links::target(functions, id.get())
                .ok_or_else(|| invalid(oid, "procedure"))?;
            let signature = target.support_signature(catalog, control, work).await?;
            if signature.arguments() != types
                || signature.return_type != result
                || signature.returns_set
            {
                return Err(invalid(oid, "procedure signature"));
            }
        }
    }
    Ok(())
}
