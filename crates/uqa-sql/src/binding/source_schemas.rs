//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The output columns of a `VALUES` list and of a join, as their query level sees them.

use super::query_expression_schema_with_control;
use super::sources::JoinSchemaBinding;
use super::SchemaScope;
use crate::ast::ColumnType;
use crate::plan::QueryPlan;
use crate::routines::RoutineResolution;
use crate::semantics::{
    alias_join_schema_with_control, join_using_output_schema_with_control,
    resolve_join_using_with_resolver,
};
use crate::{RowSchema, SQLError, SQLParam, ScalarExpr};

#[cfg(test)]
mod production_tests;

pub(super) fn join_condition_input(
    left: &RowSchema,
    right: &RowSchema,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<RowSchema, SQLError> {
    let joined = RowSchema::join_with_control(left, right, std::iter::empty::<String>(), control)?;
    joined.with_join_system_columns_with_control(left, right, true, control)
}

impl SchemaScope {
    pub(super) fn bind_values_types(
        &mut self,
        routines: &dyn RoutineResolution,
        rows: &[Vec<ScalarExpr>],
        subqueries: &[QueryPlan],
        schema: Option<&RowSchema>,
        params: &[SQLParam],
    ) -> Result<Vec<Option<ColumnType>>, SQLError> {
        self.bind_values_schema(routines, rows, subqueries, schema, params)
            .map(|schema| schema.column_types().to_vec())
    }

    pub(super) fn bind_values_schema(
        &mut self,
        routines: &dyn RoutineResolution,
        rows: &[Vec<ScalarExpr>],
        subqueries: &[QueryPlan],
        schema: Option<&RowSchema>,
        params: &[SQLParam],
    ) -> Result<RowSchema, SQLError> {
        let mut work = ();
        crate::catalog::work::inline_with(|| {
            super::preparation::values_metadata_with_work(
                self, routines, rows, subqueries, schema, params, &mut work,
            )
        })
    }

    pub(super) async fn bind_values_schema_with_work<W: crate::catalog::work::Work + Send>(
        &mut self,
        routines: &dyn RoutineResolution,
        rows: &[Vec<ScalarExpr>],
        subqueries: &[QueryPlan],
        schema: Option<&RowSchema>,
        params: &[SQLParam],
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        if W::MAY_SUSPEND {
            let owner = self.production.clone();
            crate::construction::Read::with_constructor(owner.control(), || {
                super::preparation::values_metadata_with_work(
                    self, routines, rows, subqueries, schema, params, work,
                )
            })?
            .await
        } else {
            self.bind_values_schema(routines, rows, subqueries, schema, params)
        }
    }

    pub(super) fn bind_join_output_schema(
        &mut self,
        binding: JoinSchemaBinding<'_>,
    ) -> Result<RowSchema, SQLError> {
        let JoinSchemaBinding {
            routines,
            comma,
            kind,
            on,
            using,
            natural,
            alias,
            column_aliases,
            left,
            right,
            subqueries,
            params,
            outer,
        } = binding;
        if let Some(on) = on {
            let input = join_condition_input(left, right, &self.control())?;
            let input = query_expression_schema_with_control(&input, outer, &self.control())?;
            if self.validate_references {
                self.bind_expression_type_with_control(routines, on, &input, subqueries, params)?;
                self.validate_condition(routines, on, "JOIN/ON", &input, subqueries, params)?;
            } else {
                crate::type_resolution::scalar_type_with_resolver_and_control(
                    on,
                    &input,
                    params,
                    Some(routines),
                    &self.control(),
                )?;
            }
        }
        let resolved = resolve_join_using_with_resolver(
            using,
            natural,
            left,
            right,
            routines,
            &self.control(),
        )?;
        let schema = resolved.map_or_else(
            || {
                RowSchema::join_with_control(
                    left,
                    right,
                    std::iter::empty::<String>(),
                    &self.control(),
                )
            },
            |using| {
                join_using_output_schema_with_control(kind, left, right, &using, &self.control())
            },
        )?;
        let schema =
            schema.with_join_system_columns_with_control(left, right, comma, &self.control())?;
        alias_join_schema_with_control(&schema, alias, column_aliases, &self.control())
    }
}
