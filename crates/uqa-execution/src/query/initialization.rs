//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Initialize record constructors and routine permissions for the expressions an executable plan retains.

use crate::{
    catalog::security::builtin_routines::execution::BuiltinRoutinePermissions,
    query::{binding::bind_source_plan_schema, sources::SourceContext, CTEScope},
    RowSchema,
};
use uqa_sql::{
    plan::{QueryPlan, RelationalPlan, SourcePlan},
    SQLError, SQLParam, ScalarExpr,
};

use super::privileges::routine_calls::{require_call, required_checks};
use uqa_sql::expr::composites::{AnonymousRecordTypes, CompositeTypeCatalog};

mod inputs;
pub(crate) mod records;

#[derive(Clone, Copy)]
pub(crate) struct ExpressionStartup<'a> {
    pub permissions: Option<&'a BuiltinRoutinePermissions>,
    records: Option<&'a AnonymousRecordTypes>,
    ranges: Option<&'a records::RangeScope<'a>>,
}

impl<'a> ExpressionStartup<'a> {
    pub fn select<S: Clone + Send + Sync + 'static>(
        context: &'a SourceContext<'_, S>,
        permissions: Option<&'a BuiltinRoutinePermissions>,
        has_rows: impl FnOnce(&uqa_core::memory::ProductionControl<'_>) -> Result<bool, SQLError>,
    ) -> Result<Option<Self>, SQLError> {
        let records = context
            .ctes
            .functions
            .composite_types()
            .and_then(CompositeTypeCatalog::anonymous_record_types);
        Ok((permissions.is_some()
            || (records.is_some() && has_rows(&context.ctes.production_resources()?.control())?))
        .then_some(Self {
            permissions,
            records,
            ranges: None,
        }))
    }

    pub(crate) fn in_source<T>(
        self,
        source: Option<&SourcePlan>,
        action: impl FnOnce(ExpressionStartup<'_>) -> T,
    ) -> T {
        let ranges = records::RangeScope {
            source,
            outer: self.ranges,
        };
        action(ExpressionStartup {
            ranges: Some(&ranges),
            ..self
        })
    }
}

pub fn query<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    plan: &QueryPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<(), SQLError> {
    let permissions = required_checks(&context.catalog);
    let Some(startup) = ExpressionStartup::select(context, permissions.as_ref(), |control| {
        records::plan_needs_records(uqa_sql::plan::PlanRef::Query(plan), control)
    })?
    else {
        return Ok(());
    };
    initialize(
        context,
        startup,
        plan,
        params,
        ctes,
        ctes.row_lock_outer_row().map(|row| &row.schema),
    )
}

#[derive(Clone, Copy)]
enum Startup<'a> {
    Query,
    RecursiveUnion(&'a str),
    WorkTable(&'a str),
}

pub(crate) fn initialize<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    startup: ExpressionStartup<'_>,
    plan: &QueryPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    outer: Option<&RowSchema>,
) -> Result<(), SQLError> {
    initialize_plan(context, startup, plan, params, ctes, outer, Startup::Query)
}

fn initialize_plan<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    startup: ExpressionStartup<'_>,
    plan: &QueryPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    outer: Option<&RowSchema>,
    stage: Startup<'_>,
) -> Result<(), SQLError> {
    let retained = context.ctes.queries.read_control()?;
    let control = uqa_core::memory::ProductionControl::new(
        retained.memory(),
        retained.cancellation(),
        context.ctes.runtime.cancellation,
    );
    let mut scope = ctes.copy_with_control(&control)?;
    let mut lookup = scope.enter_query_plan_scope_with_control(plan, &control)?;
    let ordered = uqa_sql::semantics::order_cte_plans_with_control(&plan.ctes, control)?;
    for cte in ordered.iter() {
        lookup.insert_deferred_with_control(
            uqa_sql::plan::RetainedCTEPlan::capture(cte, &control)?,
            &control,
        )?;
    }
    let mut visible = lookup
        .enter_visible_ctes_with_control(plan.ctes.iter().map(|cte| cte.name.as_str()), &control)?;
    let scope = &mut *visible;
    let scheduled =
        crate::query::cte::strategy::schedule_plan_ctes(context.ctes, context.volatility, plan)?;
    for scheduled in scheduled.iter() {
        if !scheduled.deferred {
            if let Some(query) = scheduled.plan.body.query() {
                let definition = scope
                    .definition_scope_for_name_with_control(&scheduled.plan.name, &control)?
                    .expect("declared CTE scope");
                let stage = if uqa_sql::semantics::cte_references_own_name_with_control(
                    scheduled.plan,
                    control,
                )? {
                    Startup::RecursiveUnion(&scheduled.plan.name)
                } else {
                    Startup::Query
                };
                initialize_plan(context, startup, query, params, &definition, outer, stage)?;
            }
        }
    }
    initialize_root(context, startup, &plan.root, params, scope, outer, stage)
}

fn initialize_root<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    startup: ExpressionStartup<'_>,
    root: &RelationalPlan,
    params: &[SQLParam],
    scope: &mut CTEScope<S>,
    outer: Option<&RowSchema>,
    stage: Startup<'_>,
) -> Result<(), SQLError> {
    match root {
        RelationalPlan::QueryBlock(block) => {
            startup.in_source(block.from.as_ref(), |startup| {
                initialize_block(context, startup, block, params, scope, outer, stage)
            })?;
        }
        RelationalPlan::SetOp {
            left,
            right,
            order_by,
            limit,
            offset,
            subqueries,
            ..
        } => {
            initialize(context, startup, left, params, scope, outer)?;
            let step = match stage {
                Startup::RecursiveUnion(name) | Startup::WorkTable(name) => {
                    Startup::WorkTable(name)
                }
                Startup::Query => Startup::Query,
            };
            initialize_plan(context, startup, right, params, scope, outer, step)?;
            for expression in order_by
                .iter()
                .map(|order| &order.expr)
                .chain(limit.as_deref())
                .chain(offset.as_deref())
            {
                expression_calls(
                    context,
                    startup,
                    expression,
                    &RowSchema::default(),
                    subqueries,
                    params,
                    scope,
                )?;
            }
        }
        RelationalPlan::Values { rows, subqueries } => {
            for expression in rows.iter().flatten() {
                expression_calls(
                    context,
                    startup,
                    expression,
                    &RowSchema::default(),
                    subqueries,
                    params,
                    scope,
                )?;
            }
        }
    }
    Ok(())
}

fn initialize_block<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    startup: ExpressionStartup<'_>,
    block: &uqa_sql::plan::QueryBlockPlan,
    params: &[SQLParam],
    scope: &mut CTEScope<S>,
    outer: Option<&RowSchema>,
    stage: Startup<'_>,
) -> Result<(), SQLError> {
    let schema = block.from.as_ref().map_or_else(
        || Ok(RowSchema::default()),
        |source| {
            bind_source_plan_schema(
                context.ctes.routines,
                source,
                params,
                scope,
                outer,
                &context.ctes.production_resources()?.control(),
            )
        },
    )?;
    let schema = uqa_sql::binding::overlay_outer_schema(&schema, outer);
    let arena_resources = context.ctes.production_resources()?;
    scope.set_scalar_subqueries(uqa_sql::plan::RetainedQueryArena::capture(
        &block.subqueries,
        &arena_resources.control(),
    )?);
    if startup.permissions.is_some() {
        if let Some(from) = &block.from {
            super::privileges::ensure_select_privileges_for_query_block(block, from, scope)?;
        }
        generated_calls(context, startup, block, params, scope)?;
    }
    let scan_projection = if let Startup::WorkTable(name) = stage {
        context
            .planning
            .work_table_projection(block, name, &arena_resources.control())?
            && !uqa_sql::semantics::sets::validation::expressions_may_return_set_with_control(
                context.relational.catalog,
                context.relational.expression_scope(scope)?.as_ref(),
                block.projections.iter().map(|projection| &projection.expr),
                &schema,
                params,
                &arena_resources.control(),
            )?
    } else {
        false
    };
    let mut initialize_expression = |expression: &ScalarExpr| {
        expression_calls(
            context,
            startup,
            expression,
            &schema,
            &block.subqueries,
            params,
            scope,
        )
    };
    if !context.planning.block_input_is_empty(block) {
        if let Some(from) = &block.from {
            inputs::visit(context.planning, from, &mut initialize_expression)?;
        }
    }
    if scan_projection {
        for expression in block.scan_input_expressions() {
            initialize_expression(expression)?;
        }
    } else {
        for expression in block.query_expressions() {
            initialize_expression(expression)?;
        }
    }
    if let Some(from) = block
        .from
        .as_ref()
        .filter(|_| !context.planning.block_input_is_empty(block))
    {
        source_calls(context, startup, from, params, scope, Some(&schema))?;
    }
    Ok(())
}

pub(crate) fn expression_calls<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    startup: ExpressionStartup<'_>,
    expression: &ScalarExpr,
    schema: &RowSchema,
    subqueries: &[QueryPlan],
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<(), SQLError> {
    let resources = context.ctes.production_resources()?;
    let control = resources.control();
    uqa_sql::expr::initialization::visit_inputs_with_control(
        expression,
        &mut |part| {
            match part {
                ScalarExpr::Column(_) | ScalarExpr::QualifiedStar(_) => {
                    records::initialize_whole_row(
                        startup,
                        context.planning,
                        part,
                        schema,
                        &control,
                    )?;
                }
                ScalarExpr::Row(items) => {
                    if let Some(types) = startup.records {
                        let scope = context.relational.expression_scope(ctes)?;
                        let observation = uqa_sql::type_resolution::ScalarTypeObservation::live(
                            Some(scope.as_ref()),
                        );
                        if let Some(fields) =
                            observation.record_fields(items, schema, params, &control)?
                        {
                            types.assign_constructor(&fields, &control)?;
                        }
                    }
                }
                ScalarExpr::Func {
                    binding: Some(binding),
                    ..
                } => {
                    if let Some(permissions) = startup.permissions {
                        require_call(context, permissions, binding, ctes)?;
                    }
                }
                ScalarExpr::Func {
                    name,
                    args,
                    binding: None,
                    ..
                }
                | ScalarExpr::WindowCall { name, args, .. } => {
                    let Some(permissions) = startup.permissions else {
                        return Ok(true);
                    };
                    let resolver = context.relational.expression_scope(ctes)?;
                    let arguments = args
                        .iter()
                        .filter(|arg| !matches!(arg, ScalarExpr::Star))
                        .map(|arg| {
                            uqa_sql::scalar_type_with_resolver(
                                arg,
                                schema,
                                params,
                                resolver.as_ref(),
                            )
                        })
                        .collect::<Result<Vec<_>, _>>()?;
                    permissions.require_analyzed_set_call(
                        name,
                        &arguments,
                        matches!(part, ScalarExpr::WindowCall { .. }),
                    )?;
                }
                ScalarExpr::ScalarSubquery(index)
                | ScalarExpr::Exists {
                    subquery: index, ..
                }
                | ScalarExpr::InSubquery {
                    subquery: index, ..
                }
                | ScalarExpr::QuantifiedSubquery {
                    subquery: index, ..
                } => {
                    let plan = subqueries.get(*index).ok_or_else(|| {
                        SQLError::Internal(
                            "expression initialization subquery slot is missing".into(),
                        )
                    })?;
                    initialize(context, startup, plan, params, ctes, Some(schema))?;
                }
                _ => {}
            }
            Ok(uqa_sql::type_resolution::relation_field_column_ref(part, schema).is_none())
        },
        &control,
    )
}

pub(crate) fn source_calls<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    startup: ExpressionStartup<'_>,
    source: &SourcePlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    outer: Option<&RowSchema>,
) -> Result<(), SQLError> {
    if context.planning.source_is_empty(source) {
        return Ok(());
    }
    match source {
        SourcePlan::Table {
            name,
            executable_query: Some(query),
            ..
        } => {
            let catalog = ctes.catalog_read_view()?;
            let resources = context.ctes.production_resources()?;
            let control = resources.control();
            let resolution = ctes.relation_name_resolution_with_control(&control)?;
            let view = if ctes.is_visible_cte_with_control(name, &control)? {
                None
            } else {
                catalog.view_resolved_with_control(&resolution, name, &control)?
            };
            let mut scope = match ctes.definition_scope_with_control(name, &control)? {
                Some(scope) => scope,
                None => ctes.copy_with_control(&control)?,
            };
            if let Some(view) = view {
                let subject = if view.security_invoker() {
                    scope.invoking_role()?.clone_with_control(&control)?
                } else {
                    control.finish(
                        catalog.view_owner_with_control(view.security.role_owner, &control)?,
                        control.empty_reservation(),
                    )?
                };
                let scope = scope.enter_privilege_subject_with_control(subject, &control)?;
                initialize(context, startup, query, params, &scope, outer)?;
            } else {
                initialize(context, startup, query, params, &scope, outer)?;
            }
        }
        SourcePlan::Table { name, .. } => {
            let Some(permissions) = startup.permissions else {
                return Ok(());
            };
            let resources = context.ctes.production_resources()?;
            let control = resources.control();
            if !ctes.is_visible_cte_with_control(name, &control)? {
                let catalog = ctes.catalog_read_view()?;
                let resolution = ctes.relation_name_resolution_with_control(&control)?;
                if let Some(view) = catalog
                    .virtual_relation_resolved_with_control(&resolution, name, &control)?
                    .and_then(uqa_sql::catalog::VirtualRelation::record_function_view)
                {
                    permissions.require_selected_with_control(view.routine, &control)?;
                }
            }
        }
        SourcePlan::Subquery { body, .. } => {
            initialize(context, startup, body, params, ctes, outer)?;
        }
        SourcePlan::Join { left, right, .. } => {
            if !context.planning.join_input_is_empty(source, false) {
                source_calls(context, startup, left, params, ctes, outer)?;
            }
            if !context.planning.join_input_is_empty(source, true) {
                source_calls(context, startup, right, params, ctes, outer)?;
            }
        }
        SourcePlan::Function {
            binding: Some(binding),
            ..
        } => {
            if let Some(permissions) = startup.permissions {
                require_call(context, permissions, binding, ctes)?;
            }
        }
        SourcePlan::FunctionGroup { functions, .. } => {
            let Some(permissions) = startup.permissions else {
                return Ok(());
            };
            for function in functions {
                if let Some(binding) = &function.binding {
                    require_call(context, permissions, binding, ctes)?;
                }
            }
        }
        _ => {}
    }
    Ok(())
}

fn generated_calls<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    startup: ExpressionStartup<'_>,
    block: &uqa_sql::plan::QueryBlockPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<(), SQLError> {
    let columns = super::privileges::with_scope(ctes, |scope| {
        uqa_sql::semantics::privileges::columns::required(block, scope)
    })?;
    generated_relation_calls(context, startup, columns, params, ctes)
}

pub(crate) fn generated_relation_calls<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    startup: ExpressionStartup<'_>,
    columns: uqa_sql::semantics::privileges::columns::ColumnDependencies,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<(), SQLError> {
    let catalog = ctes.catalog_read_view()?;
    let mut resolution = ctes.relation_name_resolution()?;
    resolution.set_lookup_mode(uqa_sql::catalog::resolution::RelationLookupMode::Bound);
    for (name, required) in columns {
        let Some(table) = catalog.table(&resolution, &name)? else {
            continue;
        };
        let schema = RowSchema::with_types(
            table.columns.iter().map(|c| c.name.clone()).collect(),
            table.columns.iter().map(|c| Some(c.ty.clone())).collect(),
        );
        for column in table.columns.iter().filter(|c| required.contains(&c.name)) {
            let Some(generated) = column
                .generated
                .as_ref()
                .filter(|g| g.kind == uqa_sql::ast::GeneratedColumnKind::Virtual)
            else {
                continue;
            };
            let expression = crate::query::generated::prepare_generated_column(&schema, generated)?;
            expression_calls(context, startup, &expression, &schema, &[], params, ctes)?;
        }
    }
    Ok(())
}
