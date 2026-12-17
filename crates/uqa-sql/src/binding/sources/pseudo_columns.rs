//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Query pseudo-column namespaces borrow relation identities and admit only their published virtual names.

use crate::{ColumnType, RowSchema, SQLError};
use uqa_core::memory::ProductionControl;

/// Local table pseudo columns take their scope from the FROM input before enclosing columns become visible.
pub fn query_expression_schema_with_control(
    source: &RowSchema,
    outer: Option<&RowSchema>,
    control: &ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    let local = with_query_table_pseudo_columns_with_control(source, control)?;
    crate::binding::overlay_outer_schema_with_control(&local, outer, control)
}

pub fn with_query_table_pseudo_columns_with_control(
    schema: &RowSchema,
    control: &ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    control.check()?;
    let mut selected = None;
    for (identity, _) in schema.typed_virtual_identities() {
        control.check()?;
        if crate::schema::columns::SystemAttribute::row_attribute(identity.column()).is_some() {
            if let Some(qualifier) = identity.qualifier() {
                if selected.is_some_and(|owner| owner != qualifier) {
                    return Ok(schema.clone());
                }
                selected = Some(qualifier);
            }
        }
    }
    let Some(qualifier) = selected else {
        return Ok(schema.clone());
    };
    // Unqualified additions cannot introduce a range table qualifier. Select
    // the metadata namespace against the same source and publish both together.
    let unqualified = schema
        .typed_virtual_identities()
        .filter(|(identity, _)| {
            identity.qualifier() == Some(qualifier)
                && matches!(
                    identity.column(),
                    crate::semantics::DOC_ID_COLUMN | crate::semantics::SCORE_COLUMN
                )
        })
        .map(|(identity, ty)| (None, identity.column(), ty));
    let document_id = ColumnType::BigInteger;
    let score = ColumnType::DoublePrecision;
    let metadata = (!schema.has_qualifier(crate::semantics::META_QUALIFIER)).then_some([
        (
            Some(crate::semantics::META_QUALIFIER),
            crate::semantics::META_DOC_ID_COLUMN,
            Some(&document_id),
        ),
        (
            Some(crate::semantics::META_QUALIFIER),
            crate::semantics::META_SCORE_COLUMN,
            Some(&score),
        ),
    ]);
    RowSchema::with_virtual_columns_with_control(
        schema,
        unqualified.chain(metadata.into_iter().flatten()),
        control,
    )
}
