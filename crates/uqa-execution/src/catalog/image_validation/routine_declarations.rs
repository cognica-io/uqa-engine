//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Join each original routine declaration with the restored type owner before activation.

mod input;
pub(super) use input::{BorrowedTypes, Cursor};
pub use input::{DeclarationTypeLookup, VariadicLookup};

use crate::catalog::CatalogReadSnapshot;
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    catalog::range_type::constructors::RangeConstructorOwners,
    routines::declaration::{CapturedDeclarationCheck, RoutineTypeCatalog},
    SQLError,
};

pub fn validate(
    snapshot: &CatalogReadSnapshot,
    types: &dyn RoutineTypeCatalog,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let ranges = &snapshot.definitions.ranges;
    let mut owners = RangeConstructorOwners::from_ranges(ranges, control)?;
    for routine in snapshot.definitions.sql_user_functions.values().flatten() {
        CapturedDeclarationCheck::from_catalog(&routine.def, &mut owners).validate(
            &routine.def,
            types,
            control,
        )?;
    }
    loop {
        control.check()?;
        if owners.finish_step()? {
            return Ok(());
        }
    }
}

#[cfg(test)]
mod tests;
