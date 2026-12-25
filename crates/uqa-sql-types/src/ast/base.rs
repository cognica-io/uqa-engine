//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::ColumnType;
use uqa_core::memory::ProductionControl;
pub fn base_type(ty: &ColumnType) -> &ColumnType {
    crate::catalog::work::inline(base_type_with_work(
        ty,
        &ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("ordinary base type lookup has no resource limit or cancellation")
}

pub async fn base_type_with_work<'a, W: crate::ast::ColumnTypeInputWork>(
    mut ty: &'a ColumnType,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<&'a ColumnType, W::Error> {
    while let ColumnType::Domain { base, .. } = ty {
        work.position(control).await?;
        ty = base;
    }
    Ok(ty.without_temporal_modifiers())
}
