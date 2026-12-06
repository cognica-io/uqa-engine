//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Check execution privileges on surviving routine calls before an executable query starts producing rows.

use crate::{
    catalog::security::builtin_routines::execution::BuiltinRoutinePermissions,
    query::{binding::bind_source_plan_schema, sources::SourceContext, CTEScope},
    RowSchema,
};
use uqa_sql::{
    catalog::security::builtin_routines::BuiltinRoutineExecution,
    plan::{QueryPlan, RelationalPlan, SourcePlan},
    SQLError, SQLParam, ScalarExpr,
};

mod inputs;

pub(crate) fn required_checks(
    context: &crate::catalog::context::CatalogContext<'_>,
) -> Option<BuiltinRoutinePermissions> {
    let role = context.current_role();
    let check_user_routines = context.catalog.sql_routines_require_execute_checks(&role);
    let permissions = context.catalog.builtin_routine_permissions(role);
    (check_user_routines || !permissions.unrestricted()).then_some(permissions)
}

pub fn query<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    plan: &QueryPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<(), SQLError> {
    let Some(permissions) = required_checks(&context.catalog) else {
        return Ok(());
    };
    initialize(
        context,
        &permissions,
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
    permissions: &BuiltinRoutinePermissions,
    plan: &QueryPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    outer: Option<&RowSchema>,
) -> Result<(), SQLError> {
    initialize_plan(
        context,
        permissions,
        plan,
        params,
        ctes,
        outer,
        Startup::Query,
    )
}

fn initialize_plan<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    permissions: &BuiltinRoutinePermissions,
    plan: &QueryPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    outer: Option<&RowSchema>,
    startup: Startup<'_>,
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
                let startup = if uqa_sql::semantics::cte_references_own_name_with_control(
                    scheduled.plan,
                    control,
                )? {
                    Startup::RecursiveUnion(&scheduled.plan.name)
                } else {
                    Startup::Query
                };
                initialize_plan(
                    context,
                    permissions,
                    query,
                    params,
                    &definition,
                    outer,
                    startup,
                )?;
            }
        }
    }
    initialize_root(
        context,
        permissions,
        &plan.root,
        params,
        scope,
        outer,
        startup,
    )
}

fn initialize_root<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    permissions: &BuiltinRoutinePermissions,
    root: &RelationalPlan,
    params: &[SQLParam],
    scope: &mut CTEScope<S>,
    outer: Option<&RowSchema>,
    startup: Startup<'_>,
) -> Result<(), SQLError> {
    match root {
        RelationalPlan::QueryBlock(block) => {
            initialize_block(context, permissions, block, params, scope, outer, startup)?;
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
            initialize(context, permissions, left, params, scope, outer)?;
            let step = match startup {
                Startup::RecursiveUnion(name) | Startup::WorkTable(name) => {
                    Startup::WorkTable(name)
                }
                Startup::Query => Startup::Query,
            };
            initialize_plan(context, permissions, right, params, scope, outer, step)?;
            for expression in order_by
                .iter()
                .map(|order| &order.expr)
                .chain(limit.as_deref())
                .chain(offset.as_deref())
            {
                expression_calls(
                    context,
                    permissions,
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
                    permissions,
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
    permissions: &BuiltinRoutinePermissions,
    block: &uqa_sql::plan::QueryBlockPlan,
    params: &[SQLParam],
    scope: &mut CTEScope<S>,
    outer: Option<&RowSchema>,
    startup: Startup<'_>,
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
    if let Some(from) = &block.from {
        super::ensure_select_privileges_for_query_block(block, from, scope)?;
    }
    generated_calls(context, permissions, block, params, scope)?;
    let scan_projection = if let Startup::WorkTable(name) = startup {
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
            permissions,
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
        source_calls(context, permissions, from, params, scope, Some(&schema))?;
    }
    Ok(())
}

fn require_call<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    permissions: &BuiltinRoutinePermissions,
    binding: &uqa_sql::ast::FunctionBinding,
    scope: &CTEScope<S>,
) -> Result<(), SQLError> {
    if binding.builtin {
        return permissions.require_execute(binding);
    }
    let resources = context.ctes.production_resources()?;
    if let Some(routine) = uqa_sql::routines::selected_bound_function_with_control(
        context.catalog.routines,
        binding,
        &resources.control(),
    )? {
        context
            .relational
            .expression_scope(scope)?
            .require_user_function_execute(&routine)?;
    }
    Ok(())
}

pub(crate) fn expression_calls<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    permissions: &BuiltinRoutinePermissions,
    expression: &ScalarExpr,
    schema: &RowSchema,
    subqueries: &[QueryPlan],
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<(), SQLError> {
    uqa_sql::catalog::security::builtin_routines::initialization::visit(expression, &mut |part| {
        match part {
            ScalarExpr::Func {
                binding: Some(binding),
                ..
            } => require_call(context, permissions, binding, ctes)?,
            ScalarExpr::Func {
                name,
                args,
                binding: None,
                ..
            }
            | ScalarExpr::WindowCall { name, args, .. } => {
                let resolver = context.relational.expression_scope(ctes)?;
                let arguments = args
                    .iter()
                    .filter(|arg| !matches!(arg, ScalarExpr::Star))
                    .map(|arg| {
                        uqa_sql::scalar_type_with_resolver(arg, schema, params, resolver.as_ref())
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
                    SQLError::Internal("builtin privilege subquery slot is missing".into())
                })?;
                initialize(context, permissions, plan, params, ctes, Some(schema))?;
            }
            _ => {}
        }
        Ok(())
    })
}

pub(crate) fn source_calls<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    permissions: &BuiltinRoutinePermissions,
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
                initialize(context, permissions, query, params, &scope, outer)?;
            } else {
                initialize(context, permissions, query, params, &scope, outer)?;
            }
        }
        SourcePlan::Table { name, .. } => {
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
            initialize(context, permissions, body, params, ctes, outer)?;
        }
        SourcePlan::Join { left, right, .. } => {
            if !context.planning.join_input_is_empty(source, false) {
                source_calls(context, permissions, left, params, ctes, outer)?;
            }
            if !context.planning.join_input_is_empty(source, true) {
                source_calls(context, permissions, right, params, ctes, outer)?;
            }
        }
        SourcePlan::Function {
            binding: Some(binding),
            ..
        } => require_call(context, permissions, binding, ctes)?,
        SourcePlan::FunctionGroup { functions, .. } => {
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
    permissions: &BuiltinRoutinePermissions,
    block: &uqa_sql::plan::QueryBlockPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
) -> Result<(), SQLError> {
    let columns = super::with_scope(ctes, |scope| {
        uqa_sql::semantics::privileges::columns::required(block, scope)
    })?;
    generated_relation_calls(context, permissions, columns, params, ctes)
}

pub(crate) fn generated_relation_calls<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    permissions: &BuiltinRoutinePermissions,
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
            expression_calls(
                context,
                permissions,
                &expression,
                &schema,
                &[],
                params,
                ctes,
            )?;
        }
    }
    Ok(())
}
