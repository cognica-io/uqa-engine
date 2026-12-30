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

/// Resolve a physical domain input, preserving the type modifier and extension base identity.
pub async fn domain_input_with_work<'a, W: crate::ast::ColumnTypeInputWork>(
    mut ty: &'a ColumnType,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<&'a ColumnType, W::Error> {
    while let ColumnType::Domain { base, .. } = ty {
        work.position(control).await?;
        if crate::catalog::system::AGEBaseType::from_column(ty).is_some() {
            break;
        }
        ty = base;
    }
    Ok(ty)
}

/// Keep the input modifiers and the identity of an extension base type when reading a literal.
pub fn literal_base(ty: &ColumnType) -> &ColumnType {
    crate::catalog::work::inline(domain_input_with_work(
        ty,
        &ProductionControl::uncontrolled(),
        &mut (),
    ))
    .expect("ordinary domain input lookup cannot be cancelled")
}

pub async fn base_type_with_work<'a, W: crate::ast::ColumnTypeInputWork>(
    ty: &'a ColumnType,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<&'a ColumnType, W::Error> {
    Ok(domain_input_with_work(ty, control, work)
        .await?
        .without_temporal_modifiers())
}
