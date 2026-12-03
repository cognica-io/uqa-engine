//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Collation selection borrows catalog ACLs and admits only parsed names and namespace workspace.

use super::super::input::namespaced::{self, NamespacedObject};
use super::{CatalogContext, SQLError};
use uqa_core::memory::ProductionControl;

pub fn resolve_expression_collation_oid_with_control(
    context: &CatalogContext<'_>,
    input: &str,
    control: &ProductionControl<'_>,
) -> Result<u32, SQLError> {
    let oid = resolve_named_collation(context, input, false, control)?;
    u32::try_from(oid).map_err(|_| SQLError::Internal("invalid collation identity".into()))
}

pub(super) fn resolve_named_collation(
    context: &CatalogContext<'_>,
    input: &str,
    missing_schema_ok: bool,
    control: &ProductionControl<'_>,
) -> Result<i64, SQLError> {
    namespaced::resolve(
        context,
        NamespacedObject::Collation,
        input,
        missing_schema_ok,
        control,
    )
}
