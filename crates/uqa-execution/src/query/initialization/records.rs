//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Record constructors in executable expressions and the range that supplies each whole row.

use uqa_core::memory::{ProductionControl, ProductionMap};
use uqa_sql::schema::ScalarTypeSchema;
use uqa_sql::{
    plan::{CTEPlan, PlanRef, QueryPlan, SourcePlan},
    SQLError, ScalarExpr,
};

pub(super) struct RangeScope<'a> {
    pub(super) source: Option<&'a SourcePlan>,
    pub(super) outer: Option<&'a Self>,
}

impl RangeScope<'_> {
    pub(super) fn resolve(&self, name: &str) -> Option<&SourcePlan> {
        self.source
            .and_then(|source| source.visible_source(name))
            .or_else(|| self.outer.and_then(|outer| outer.resolve(name)))
    }
}

pub(super) fn initialize_whole_row<S: Clone>(
    startup: super::ExpressionStartup<'_>,
    planning: &dyn crate::query::sources::context::SourcePlanning<S>,
    expression: &ScalarExpr,
    schema: &uqa_sql::RowSchema,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let Some(registry) = startup.records else {
        return Ok(());
    };
    let Some(qualifier) = uqa_sql::type_resolution::whole_row_qualifier(expression, schema) else {
        return Ok(());
    };
    if schema.scalar_function_source(qualifier)
        || matches!(
            schema.whole_row_type(qualifier),
            Some(uqa_sql::ColumnType::Composite(_))
        )
    {
        return Ok(());
    }
    let Some(range) = startup.ranges.and_then(|scope| scope.resolve(qualifier)) else {
        return Ok(());
    };
    if planning.constructs_whole_row(range, control)? {
        registry.assign_whole_row(
            &schema.whole_row_fields_with_control(qualifier, control)?,
            control,
        )?;
    }
    Ok(())
}

pub(crate) fn plan_needs_records(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    needs_records(
        |visit| plan.visit_sources(visit),
        |visit| plan.try_visit_scalar_expressions(visit),
        control,
    )
}

pub(crate) fn mutation_needs_records<'a, I: IntoIterator<Item = &'a QueryPlan>>(
    ctes: &'a [CTEPlan],
    expressions: impl IntoIterator<Item = &'a ScalarExpr>,
    queries: impl Fn() -> I,
    source: Option<&'a SourcePlan>,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    needs_records(
        |visit| uqa_sql::plan::visit_mutation_sources(ctes, queries(), source, visit),
        |visit| {
            uqa_sql::plan::try_visit_mutation_expressions(
                ctes,
                expressions,
                queries(),
                source,
                visit,
            )
        },
        control,
    )
}

fn needs_records<'a>(
    sources: impl FnOnce(&mut dyn FnMut(&'a SourcePlan)),
    expressions: impl FnOnce(&mut dyn FnMut(&'a ScalarExpr) -> Result<(), ()>) -> Result<(), ()>,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let mut ranges = ProductionMap::new(*control);
    let mut result = Ok(());
    sources(&mut |source| {
        if result.is_ok()
            && matches!(
                source,
                SourcePlan::Subquery { .. }
                    | SourcePlan::Values { .. }
                    | SourcePlan::Table {
                        executable_query: Some(_),
                        ..
                    }
            )
        {
            if let Some(name) = source.visible_qualifier() {
                result = ranges
                    .insert_copy(name, ())
                    .map(|_| ())
                    .map_err(SQLError::from);
            }
        }
    });
    result?;
    control.check()?;
    Ok(expressions(&mut |root| {
        if root.any_node(|part| match part {
            ScalarExpr::Row(_) => true,
            ScalarExpr::Column(name) | ScalarExpr::QualifiedStar(name) => {
                ranges.get(&name.as_str()).is_some()
            }
            _ => false,
        }) {
            Err(())
        } else {
            Ok(())
        }
    })
    .is_err())
}
