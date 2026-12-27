//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! PL/pgSQL keeps the selected conversion, including an I/O fallback, until a
//! referenced procedure changes. The cast row is a lookup input, not a dependency
//! of the resulting expression. A prepared assignment and the session's runtime
//! coercions own separate sets of these expressions.

use crate::{
    ast::CastContext,
    catalog::{
        casts::CastConversion,
        type_metadata::{pg_type_modifier, pg_type_oid},
    },
    expr::SQLValueCatalog,
    type_resolution::declared_cast,
    ColumnType, SQLError,
};
use std::sync::Mutex;
use uqa_core::memory::{OwnedMap, ProductionControl};

#[derive(Clone, Copy, PartialEq, Eq, PartialOrd, Ord)]
struct CastType {
    oid: i64,
    modifier: i64,
}

impl From<&ColumnType> for CastType {
    fn from(ty: &ColumnType) -> Self {
        Self {
            oid: pg_type_oid(ty),
            modifier: pg_type_modifier(ty),
        }
    }
}

#[derive(Clone, Copy)]
struct Selection {
    conversion: Option<CastConversion>,
    revision: Option<[u8; 16]>,
}

impl Selection {
    fn revision(
        conversion: Option<CastConversion>,
        catalog: &dyn SQLValueCatalog,
    ) -> Result<Option<[u8; 16]>, SQLError> {
        match conversion.and_then(CastConversion::function_oid) {
            Some(oid) => catalog.value_routine_revision(oid.get()),
            None => Ok(None),
        }
    }
}

#[derive(Default)]
pub struct ProceduralCasts {
    selections: Mutex<OwnedMap<(CastType, CastType), Selection>>,
}

impl ProceduralCasts {
    /// Release this owner's planned assignment conversions and their reservations.
    pub fn clear(&self) {
        self.selections.lock().expect("cast selections").clear();
    }
}

/// Retain the declared input type even when the value is null. Only procedural
/// assignments have an expression owner beyond the current evaluation.
#[derive(Clone, Copy)]
pub struct AssignmentSource<'a> {
    pub(crate) ty: Option<&'a ColumnType>,
    owner: Option<(&'a ProceduralCasts, ProductionControl<'a>)>,
}

impl<'a> From<Option<&'a ColumnType>> for AssignmentSource<'a> {
    fn from(ty: Option<&'a ColumnType>) -> Self {
        Self { ty, owner: None }
    }
}

impl<'a> AssignmentSource<'a> {
    pub fn procedural(
        ty: Option<&'a ColumnType>,
        owner: &'a ProceduralCasts,
        control: ProductionControl<'a>,
    ) -> Self {
        Self {
            ty,
            owner: Some((owner, control)),
        }
    }

    pub(crate) fn select(
        self,
        source: &ColumnType,
        target: &ColumnType,
        catalog: &dyn SQLValueCatalog,
        context: CastContext,
    ) -> Result<Option<CastConversion>, SQLError> {
        let resolve =
            || declared_cast(source, target, Some(catalog), context).map(|row| row.conversion);
        let Some((owner, control)) = self.owner else {
            return Ok(resolve());
        };
        control.check()?;
        let key = (source.into(), target.into());
        // Catalog reads can invoke providers. Never hold the map during lookup or execution.
        let cached = owner
            .selections
            .lock()
            .expect("cast selections")
            .get(&key)
            .copied();
        if let Some(saved) = cached {
            if saved.revision == Selection::revision(saved.conversion, catalog)? {
                return Ok(saved.conversion);
            }
        }
        let conversion = resolve();
        let selection = Selection {
            conversion,
            revision: Selection::revision(conversion, catalog)?,
        };
        let mut selections = owner.selections.lock().expect("cast selections");
        if let Some(budget) = control.budget() {
            selections.insert_budgeted(key, selection, budget)?;
        } else {
            selections.insert(key, selection);
        }
        Ok(conversion)
    }
}
