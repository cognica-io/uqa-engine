//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve catalog references to routine OIDs in one pass over the retained overloads.

use crate::{catalog::projection, routines::targets::RoutineTarget};
use std::sync::Arc;
use uqa_core::memory::{BudgetedMap, ProductionControl};
use uqa_sql::{
    catalog::CatalogWork,
    routines::{registry::RoutineRegistry, SQLRoutine},
    SQLError,
};

pub(super) async fn bind<'a>(
    routines: &'a RoutineRegistry,
    functions: &mut BudgetedMap<u32, Option<&'a SQLRoutine>>,
    control: &ProductionControl<'_>,
    work: &mut (impl CatalogWork + Send),
) -> Result<(), SQLError> {
    for routines in routines.values() {
        work.checkpoint().await?;
        for routine in routines {
            control.check()?;
            work.checkpoint().await?;
            let oid = u32::try_from(projection::user_routine_catalog_oid(routine)?)
                .map_err(|_| SQLError::Internal("invalid stored routine OID".into()))?;
            if let Some(selected) = functions.get_mut(&oid) {
                if selected.replace(routine).is_some() {
                    return Err(SQLError::Internal(format!(
                        "duplicate stored routine OID {oid}"
                    )));
                }
            }
        }
    }
    Ok(())
}

pub(super) fn target(
    functions: &BudgetedMap<u32, Option<&SQLRoutine>>,
    oid: u32,
) -> Option<RoutineTarget> {
    match functions.get(&oid).copied().flatten() {
        Some(routine) => Some(RoutineTarget::User(Arc::clone(routine))),
        None => projection::builtin_routine_identity(oid).map(RoutineTarget::Builtin),
    }
}
