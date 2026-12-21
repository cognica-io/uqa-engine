//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Initialize live routine calls before mutation triggers, CTE effects or row production.

use super::statement::context::MutationStatementContext;
use crate::{
    query::{
        binding::bind_source_plan_schema,
        initialization::{self, ExpressionStartup},
        privileges::routine_calls,
        CTEScope,
    },
    RowSchema,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    ast::ReturningAliases,
    catalog::roles::RoleReference,
    plan::{CTEPlan, DeletePlan, InsertPlan, MergePlan, QueryPlan, SourcePlan, UpdatePlan},
    SQLError, SQLParam, ScalarExpr,
};

struct Inputs<'a> {
    table: &'a str,
    qualifier: &'a str,
    aliased: bool,
    aliases: &'a ReturningAliases,
    ctes: &'a [CTEPlan],
    subqueries: &'a [QueryPlan],
    source: Option<&'a SourcePlan>,
    input: Option<&'a QueryPlan>,
    expressions: Produced<Vec<&'a ScalarExpr>>,
    subject: Option<&'a RoleReference>,
    relations_bound: bool,
    insert: Option<&'a InsertPlan>,
}

impl<'a> Inputs<'a> {
    fn conflict_update_expressions(&self) -> impl Iterator<Item = &'a ScalarExpr> {
        self.insert
            .into_iter()
            .flat_map(InsertPlan::conflict_update_expressions)
    }

    fn has_conflict_update(&self) -> bool {
        self.conflict_update_expressions().next().is_some()
    }
}

pub fn insert<S: Clone + Send + Sync + 'static>(
    context: &MutationStatementContext<'_, S>,
    statement: &InsertPlan,
    params: &[SQLParam],
    inherited: Option<&CTEScope<S>>,
) -> Result<(), SQLError> {
    initialize(
        context,
        |control| {
            initialization::records::mutation_needs_records(
                &statement.ctes,
                statement.expressions(),
                || statement.query_inputs(),
                None,
                control,
            )
        },
        |control| {
            Ok(Inputs {
                table: &statement.table,
                qualifier: &statement.target_qualifier,
                aliased: statement.target_alias.is_some(),
                aliases: &statement.returning_aliases,
                ctes: &statement.ctes,
                subqueries: &statement.subqueries,
                source: None,
                input: statement.source.as_deref(),
                expressions: retained_expressions(control, statement.expressions(), None)?,
                subject: statement.statement_privilege_subject.as_ref(),
                relations_bound: statement.relations_bound,
                insert: Some(statement),
            })
        },
        params,
        inherited,
    )
}

pub fn update<S: Clone + Send + Sync + 'static>(
    context: &MutationStatementContext<'_, S>,
    statement: &UpdatePlan,
    params: &[SQLParam],
    inherited: Option<&CTEScope<S>>,
) -> Result<(), SQLError> {
    initialize(
        context,
        |control| {
            initialization::records::mutation_needs_records(
                &statement.ctes,
                statement.expressions(),
                || statement.query_inputs(),
                statement.source_input(),
                control,
            )
        },
        |control| {
            Ok(Inputs {
                table: &statement.table,
                qualifier: &statement.target_qualifier,
                aliased: statement.target_alias.is_some(),
                aliases: &statement.returning_aliases,
                ctes: &statement.ctes,
                subqueries: &statement.subqueries,
                source: statement.source.as_deref(),
                input: None,
                expressions: retained_expressions(
                    control,
                    statement.expressions(),
                    statement.source.as_deref(),
                )?,
                subject: statement.statement_privilege_subject.as_ref(),
                relations_bound: statement.relations_bound,
                insert: None,
            })
        },
        params,
        inherited,
    )
}

pub fn delete<S: Clone + Send + Sync + 'static>(
    context: &MutationStatementContext<'_, S>,
    statement: &DeletePlan,
    params: &[SQLParam],
    inherited: Option<&CTEScope<S>>,
) -> Result<(), SQLError> {
    initialize(
        context,
        |control| {
            initialization::records::mutation_needs_records(
                &statement.ctes,
                statement.expressions(),
                || statement.query_inputs(),
                statement.source_input(),
                control,
            )
        },
        |control| {
            Ok(Inputs {
                table: &statement.table,
                qualifier: &statement.target_qualifier,
                aliased: statement.target_alias.is_some(),
                aliases: &statement.returning_aliases,
                ctes: &statement.ctes,
                subqueries: &statement.subqueries,
                source: statement.source.as_deref(),
                input: None,
                expressions: retained_expressions(
                    control,
                    statement.expressions(),
                    statement.source.as_deref(),
                )?,
                subject: statement.statement_privilege_subject.as_ref(),
                relations_bound: statement.relations_bound,
                insert: None,
            })
        },
        params,
        inherited,
    )
}

pub fn merge<S: Clone + Send + Sync + 'static>(
    context: &MutationStatementContext<'_, S>,
    statement: &MergePlan,
    params: &[SQLParam],
    inherited: Option<&CTEScope<S>>,
) -> Result<(), SQLError> {
    initialize(
        context,
        |control| {
            initialization::records::mutation_needs_records(
                &statement.ctes,
                statement.expressions(),
                || statement.query_inputs(),
                statement.source_input(),
                control,
            )
        },
        |control| {
            Ok(Inputs {
                table: &statement.target,
                qualifier: &statement.target_qualifier,
                aliased: statement.target_alias.is_some(),
                aliases: &statement.returning_aliases,
                ctes: &statement.ctes,
                subqueries: &statement.subqueries,
                source: Some(&statement.source),
                input: None,
                expressions: retained_expressions(
                    control,
                    statement.expressions(),
                    Some(&statement.source),
                )?,
                subject: statement.statement_privilege_subject.as_ref(),
                relations_bound: false,
                insert: None,
            })
        },
        params,
        inherited,
    )
}

fn retained_expressions<'a>(
    control: ProductionControl<'_>,
    expressions: impl IntoIterator<Item = &'a ScalarExpr>,
    source: Option<&'a SourcePlan>,
) -> Result<Produced<Vec<&'a ScalarExpr>>, SQLError> {
    let mut retained = ProductionVec::new(control);
    for expression in expressions {
        retained.push_copy(expression)?;
    }
    if let Some(source) = source {
        source.try_visit_expressions(&mut |expression| {
            retained.push_copy(expression).map(|()| true)
        })?;
    }
    Ok(retained.finish()?)
}

fn initialize<'a, S: Clone + Send + Sync + 'static>(
    context: &MutationStatementContext<'_, S>,
    has_rows: impl FnOnce(&ProductionControl<'_>) -> Result<bool, SQLError>,
    inputs: impl FnOnce(ProductionControl<'_>) -> Result<Inputs<'a>, SQLError>,
    params: &[SQLParam],
    inherited: Option<&CTEScope<S>>,
) -> Result<(), SQLError> {
    let permissions = routine_calls::required_checks(&context.query.source.catalog);
    let Some(startup) =
        ExpressionStartup::select(&context.query.source, permissions.as_ref(), has_rows)?
    else {
        return Ok(());
    };
    let retained = context.query.source.ctes.queries.read_control()?;
    let control = ProductionControl::new(
        retained.memory(),
        retained.cancellation(),
        context.query.source.ctes.runtime.cancellation,
    );
    let inputs = inputs(control)?;
    startup.in_source(inputs.source, |startup| {
        initialize_inputs(context, startup, &inputs, params, inherited, &control)
    })
}

fn initialize_inputs<S: Clone + Send + Sync + 'static>(
    context: &MutationStatementContext<'_, S>,
    startup: ExpressionStartup<'_>,
    inputs: &Inputs<'_>,
    params: &[SQLParam],
    inherited: Option<&CTEScope<S>>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let mut scope = context
        .mutation
        .scopes
        .command_scope(inputs.subject, inputs.relations_bound)?;
    if let Some(parent) = inherited {
        scope.inherit_cte_bindings_with_control(parent, control)?;
    }
    for cte in inputs.ctes {
        scope.insert_deferred_with_control(
            uqa_sql::plan::RetainedCTEPlan::capture(cte, control)?,
            control,
        )?;
    }
    scope.set_scalar_subqueries(uqa_sql::plan::RetainedQueryArena::capture(
        inputs.subqueries,
        control,
    )?);
    let mut visible = scope.enter_visible_ctes_with_control(
        inputs.ctes.iter().map(|cte| cte.name.as_str()),
        control,
    )?;
    let scope = &mut *visible;
    if let Some(source) = inputs.source.filter(|_| startup.permissions.is_some()) {
        crate::query::privileges::ensure_select_privileges_for_source_expressions(
            source,
            &inputs.expressions,
            scope,
        )?;
    }
    let (schema, conflict_schema) = expression_schemas(context, inputs, params, scope)?;
    if let Some(input) = inputs.input {
        initialization::initialize(&context.query.source, startup, input, params, scope, None)?;
    }
    if startup.permissions.is_some() {
        let required = generated_columns(inputs, scope)?;
        initialization::generated_relation_calls(
            &context.query.source,
            startup,
            required,
            params,
            scope,
        )?;
    }
    for expression in inputs.expressions.iter() {
        let expression_schema = if inputs
            .conflict_update_expressions()
            .any(|other| std::ptr::eq(other, *expression))
        {
            conflict_schema.as_ref().unwrap_or(&schema)
        } else {
            &schema
        };
        initialization::expression_calls(
            &context.query.source,
            startup,
            expression,
            expression_schema,
            inputs.subqueries,
            params,
            scope,
        )?;
    }
    if let Some(source) = inputs.source {
        initialization::source_calls(
            &context.query.source,
            startup,
            source,
            params,
            scope,
            Some(&schema),
        )?;
    }
    Ok(())
}

fn expression_schemas<S: Clone + Send + Sync + 'static>(
    context: &MutationStatementContext<'_, S>,
    inputs: &Inputs<'_>,
    params: &[SQLParam],
    scope: &CTEScope<S>,
) -> Result<(RowSchema, Option<RowSchema>), SQLError> {
    let target = uqa_sql::semantics::returning::returning_range_schema(
        context.mutation.preparation.returning.catalog,
        inputs.table,
        inputs.qualifier,
        inputs.aliased,
    )?;
    let source = inputs
        .source
        .map(|source| {
            bind_source_plan_schema(
                context.query.source.ctes.routines,
                source,
                params,
                scope,
                None,
                &context.query.source.ctes.production_resources()?.control(),
            )
        })
        .transpose()?;
    let schema = uqa_sql::semantics::returning_expression_schema(
        &target,
        inputs.qualifier,
        inputs.aliases,
        source.as_ref(),
    );
    let conflict_schema = inputs.has_conflict_update().then(|| {
        let excluded = RowSchema::with_relation_qualifier(&target, "excluded");
        RowSchema::join(&schema, &excluded, std::iter::empty::<String>())
    });
    Ok((schema, conflict_schema))
}

fn generated_columns<S: Clone>(
    inputs: &Inputs<'_>,
    scope: &CTEScope<S>,
) -> Result<uqa_sql::semantics::privileges::columns::ColumnDependencies, SQLError> {
    crate::query::privileges::with_scope(scope, |scope| {
        let mut qualifiers = std::collections::BTreeSet::from([
            inputs.table.to_string(),
            inputs.qualifier.to_string(),
            inputs.aliases.old.clone(),
            inputs.aliases.new.clone(),
        ]);
        if inputs.has_conflict_update() {
            qualifiers.insert("excluded".into());
        }
        let mut columns = uqa_sql::semantics::privileges::columns::for_target_expressions(
            inputs.table,
            &qualifiers,
            &inputs.expressions,
            scope,
        )?;
        if let Some(source) = inputs.source {
            let additional = uqa_sql::semantics::privileges::columns::for_source_expressions(
                source,
                &inputs.expressions,
                scope,
            )?;
            uqa_sql::semantics::privileges::columns::merge(&mut columns, additional, scope)?;
        }
        Ok(columns)
    })
}

mod explain;
pub use explain::explain;

#[cfg(test)]
mod tests;
