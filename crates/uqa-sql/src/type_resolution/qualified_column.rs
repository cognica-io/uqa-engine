//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Qualified-column binding against structured physical schemas.

use crate::ast::ColumnType;
use crate::SQLError;

use crate::schema::ScalarTypeSchema;

pub(super) fn resolve_with_control(
    schema: &dyn ScalarTypeSchema,
    qualifier: &str,
    column: &crate::ast::ReferenceName,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<uqa_core::memory::Produced<ColumnType>>, SQLError> {
    control.check()?;
    let namespace = column.namespace()?;
    if schema.qualified_column_is_ambiguous(qualifier, column) {
        return Err(SQLError::AmbiguousColumn(column.to_string()));
    }
    if !schema.has_qualifier(qualifier)
        || namespace.is_some_and(|owner| {
            schema
                .physical_schema()
                .is_some_and(|input| !input.names_relation_in_schema(owner, qualifier))
        })
    {
        return Err(schema.physical_schema().map_or_else(
            || SQLError::missing_from_entry(qualifier),
            |schema| schema.unknown_range(namespace, qualifier, None),
        ));
    }
    if !schema.has_qualified_column(qualifier, column) && !schema.columns_are_open(Some(qualifier))
    {
        return Err(schema.physical_schema().map_or_else(
            || SQLError::unknown_qualified_column(qualifier, column),
            |schema| schema.missing_qualified_column(qualifier, column),
        ));
    }
    schema
        .qualified_type(qualifier, column)
        .map(|ty| ty.clone_with_control(control).map_err(Into::into))
        .transpose()
}
