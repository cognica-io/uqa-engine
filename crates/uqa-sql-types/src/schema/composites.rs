//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::ColumnType;
/// Whether values of a type carry a collation.
#[must_use]
pub fn type_is_collatable(ty: &ColumnType) -> bool {
    crate::catalog::work::inline(type_is_collatable_from(
        ty,
        &uqa_core::memory::ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("ordinary type collation inspection cannot be cancelled")
}

pub async fn type_is_collatable_from<W: crate::ast::ColumnTypeInputWork>(
    mut ty: &ColumnType,
    control: &uqa_core::memory::ProductionControl<'_>,
    work: &mut W,
) -> Result<bool, W::Error> {
    loop {
        control.check()?;
        work.checkpoint().await?;
        control.check()?;
        match ty {
            _ if crate::catalog::system::AGEBaseType::from_column(ty).is_some() => {
                return Ok(false)
            }
            ColumnType::Domain { base, .. } | ColumnType::Array(base) => ty = base,
            _ => break,
        }
    }
    // Only resolved scalar types have pg_type metadata. Arrays and domains
    // follow their element or base type through the traversal above.
    Ok(!matches!(ty, ColumnType::Named(_))
        && crate::catalog::type_metadata::pg_type_collation_oid(ty) != 0)
}
