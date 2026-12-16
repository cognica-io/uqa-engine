//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind one catalog signature during DDL and revalidate the same identity during restoration.

use super::CatalogReadView;
use crate::routines::targets::RoutineTarget;
use std::num::NonZeroU32;
use uqa_core::memory::ProductionControl;
use uqa_sql::{
    ast::CastContext,
    catalog::{
        casts::{CastConversion, CastFunction, CastKey},
        CatalogWork,
    },
    SQLError,
};

impl RoutineTarget {
    pub(crate) async fn cast_conversion(
        &self,
        catalog: &CatalogReadView,
        key: CastKey,
        oid: u32,
        control: &ProductionControl<'_>,
        work: &mut (impl CatalogWork + Send),
    ) -> Result<CastConversion, SQLError> {
        let signature = self.support_signature(catalog, control, work).await?;
        let invalid = || SQLError::Internal("invalid cast procedure signature".into());
        let mut arguments = [0; CastFunction::MAX_ARGUMENTS + 1];
        for (slot, &ty) in arguments.iter_mut().zip(signature.arguments()) {
            *slot = u32::try_from(ty).map_err(|_| invalid())?;
        }
        CastFunction {
            oid: NonZeroU32::new(oid).ok_or_else(invalid)?,
            arguments: &arguments[..signature.arguments().len()],
            result: u32::try_from(signature.return_type).map_err(|_| invalid())?,
            normal: signature.normal,
            returns_set: signature.returns_set,
        }
        .conversion(key, |source, target| {
            source == target
                || CastKey::new(source, target)
                    .and_then(|pair| catalog.cast_row(pair))
                    .is_some_and(|cast| {
                        cast.method == CastConversion::Binary.code()
                            && cast.context == CastContext::Implicit.code()
                    })
        })
    }
}
