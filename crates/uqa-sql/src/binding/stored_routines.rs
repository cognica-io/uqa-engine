//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Exact routine binding for catalog-owned statements.

use crate::ast::FunctionBinding;
use crate::plan::{CommandPlan, QueryPlan, RelationalPlan, SourcePlan, UnifiedPlan};
use crate::{binding::context::BindingContext, routines::RoutineResolution};
use crate::{RowSchema, SQLError};

/// Routine metadata and immutable namespace inputs for a stored statement.
pub struct CatalogRoutineContext<'a, 'q> {
    pub routines: &'a dyn RoutineResolution,
    pub binding: &'a BindingContext<'q>,
}

pub struct BoundStatementRoutines {
    pub query: Option<QueryPlan>,
    /// What binding recorded for the statement's syntax, in syntax order.
    pub sites: super::syntax_sites::SyntaxSites,
    /// The columns a query statement returns; a command's binding query is not its result.
    pub query_output: Option<RowSchema>,
}

/// New syntax records its selected callable. Loading existing syntax preserves an unqualified call that still resolves through the runtime registry before its ordinary builtin fallback.
#[derive(Clone, Copy, PartialEq, Eq)]
pub enum StoredCallOrigin {
    Definition,
    Persisted,
}

impl StoredCallOrigin {
    pub(crate) fn keeps_runtime_lookup(
        self,
        name: &str,
        original: Option<&FunctionBinding>,
        selected: &FunctionBinding,
    ) -> bool {
        self.keeps_unqualified_runtime_lookup(original, selected)
            && uqa_core::RelationIdentity::try_borrowed_reference(name)
                .is_ok_and(|identity| identity.schema.is_none())
    }

    pub(crate) fn keeps_unqualified_runtime_lookup(
        self,
        original: Option<&FunctionBinding>,
        selected: &FunctionBinding,
    ) -> bool {
        self == Self::Persisted
            && original.is_none()
            && selected.builtin
            && selected.object_id.is_none()
            && selected.invocation.is_none()
            && selected.value_binding.is_none()
            && selected.resolution_error.is_none()
            && selected.dispatch.is_none()
            && selected.input_collation.is_none()
    }
}

#[derive(Debug, Clone)]
pub struct BoundRoutineReference {
    pub name: String,
    pub binding: Option<FunctionBinding>,
}

mod command;

/// Bind the written catalog statement against the namespace in which it will execute.
pub fn bind_catalog_statement_routines(
    context: &CatalogRoutineContext<'_, '_>,
    plan: &UnifiedPlan,
    params: &[crate::SQLParam],
) -> Result<BoundStatementRoutines, SQLError> {
    bind_prepared_catalog_statement_routines(context, plan, plan, params)
}

/// Preserve the original syntax positions when input analysis has converted literals.
pub(crate) fn bind_prepared_catalog_statement_routines(
    context: &CatalogRoutineContext<'_, '_>,
    syntax: &UnifiedPlan,
    prepared: &UnifiedPlan,
    params: &[crate::SQLParam],
) -> Result<BoundStatementRoutines, SQLError> {
    let scope = super::SchemaScope::for_analysis(context.binding)?;
    bind_catalog_statement(
        scope,
        context.routines,
        syntax,
        prepared.clone(),
        params,
        None,
    )
}

pub(super) fn bind_catalog_statement_composite_inputs(
    context: &CatalogRoutineContext<'_, '_>,
    plan: &UnifiedPlan,
    params: &[crate::SQLParam],
    outer: Option<&RowSchema>,
) -> Result<BoundStatementRoutines, SQLError> {
    let mut scope = super::SchemaScope::for_analysis(context.binding)?;
    scope.scalar_binding = super::ScalarBindingMode::CompositeInputs;
    scope.stored_expression_outer = outer.cloned();
    bind_catalog_statement(scope, context.routines, plan, plan.clone(), params, outer)
}

fn bind_catalog_statement(
    mut scope: super::SchemaScope,
    routines: &dyn RoutineResolution,
    syntax: &UnifiedPlan,
    mut plan: UnifiedPlan,
    params: &[crate::SQLParam],
    outer: Option<&RowSchema>,
) -> Result<BoundStatementRoutines, SQLError> {
    let query_output = crate::catalog::work::inline(bind_statement(
        &mut scope,
        routines,
        &mut plan,
        params,
        outer,
        &mut (),
    ))?;
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    let sites =
        crate::catalog::work::inline(super::syntax_sites::statement_syntax_sites_with_work(
            syntax.into(),
            (&plan).into(),
            &control,
            &mut (),
        ))?
        .into_uncontrolled()
        .expect("ordinary statement syntax sites");
    let query = match plan {
        UnifiedPlan::Query(query) => Some(*query),
        UnifiedPlan::Command(command) => command::bound_command_query(*command),
    };
    Ok(BoundStatementRoutines {
        query,
        sites,
        query_output,
    })
}

/// A stored mutation uses the same clause scopes and subquery ownership as the executing command.
async fn bind_statement<W: crate::catalog::work::Work + Send>(
    scope: &mut super::SchemaScope,
    routines: &dyn RoutineResolution,
    statement: &mut UnifiedPlan,
    params: &[crate::SQLParam],
    outer: Option<&RowSchema>,
    work: &mut W,
) -> Result<Option<RowSchema>, SQLError> {
    scope.preserve_syntax_shape = true;
    mark_catalog_statement_relations_bound(statement)?;
    match statement {
        UnifiedPlan::Query(query) => scope
            .bind_query_routines_for_storage_with_work(routines, query, params, outer, work)
            .await
            .map(Some),
        UnifiedPlan::Command(command) => {
            if !matches!(command.as_ref(), CommandPlan::Notify { .. }) {
                scope
                    .bind_command_routines_for_storage_with_work(
                        routines, command, params, outer, work,
                    )
                    .await?;
            }
            Ok(None)
        }
    }
}

/// Pair the written statement with the bound fields of its original command or query.
pub(crate) async fn statement_syntax_sites_from(
    routines: &dyn RoutineResolution,
    mut plan: crate::plan::copy::stored_plan::BoundPlan,
    params: &[crate::SQLParam],
    snapshot: &super::production::ControlledBindingSnapshot,
    control: &uqa_core::memory::ProductionControl<'_>,
    input: &mut uqa_core::image_io::AsyncImageInput<'_>,
) -> Result<uqa_core::memory::Produced<super::syntax_sites::SyntaxSites>, SQLError> {
    use crate::plan::copy::stored_plan::BindingSyntax;
    let (statement, workspace) = plan.binding_parts();
    let original = workspace.statement(
        statement
            .capture_syntax_before_binding(control, input)
            .await?,
    );
    let mut scope = super::SchemaScope::for_analysis_with_control(
        snapshot.context_with_control(control)?,
        control,
    )?;
    bind_statement(&mut scope, routines, statement, params, None, input).await?;
    let sites = super::syntax_sites::statement_syntax_sites_with_work(
        (&*original).into(),
        (&*statement).into(),
        control,
        input,
    )
    .await?;
    original.retire(control, input).await?;
    plan.retain_storage(scope.stored_binding_memory.take().into());
    plan.retire(control, input).await?;
    Ok(sites)
}

pub fn mark_catalog_statement_relations_bound(plan: &mut UnifiedPlan) -> Result<(), SQLError> {
    match plan {
        UnifiedPlan::Query(query) => mark_query_relations_bound(query),
        UnifiedPlan::Command(command) => match command.as_mut() {
            CommandPlan::Insert(plan) => {
                plan.relations_bound = true;
                for cte in &mut plan.ctes {
                    mark_cte_relations_bound(&mut cte.body);
                }
                if let Some(source) = &mut plan.source {
                    mark_query_relations_bound(source);
                }
                for subquery in &mut plan.subqueries {
                    mark_query_relations_bound(subquery);
                }
            }
            CommandPlan::Update(plan) => {
                plan.relations_bound = true;
                for cte in &mut plan.ctes {
                    mark_cte_relations_bound(&mut cte.body);
                }
                if let Some(source) = &mut plan.source {
                    mark_source_relations_bound(source);
                }
                for subquery in &mut plan.subqueries {
                    mark_query_relations_bound(subquery);
                }
            }
            CommandPlan::Delete(plan) => {
                plan.relations_bound = true;
                for cte in &mut plan.ctes {
                    mark_cte_relations_bound(&mut cte.body);
                }
                if let Some(source) = &mut plan.source {
                    mark_source_relations_bound(source);
                }
                for subquery in &mut plan.subqueries {
                    mark_query_relations_bound(subquery);
                }
            }
            CommandPlan::Notify { .. } => {}
            CommandPlan::Merge(plan) => {
                for cte in &mut plan.ctes {
                    mark_cte_relations_bound(&mut cte.body);
                }
                mark_source_relations_bound(&mut plan.source);
                for subquery in &mut plan.subqueries {
                    mark_query_relations_bound(subquery);
                }
            }
            _ => {
                return Err(SQLError::Internal(
                    "catalog-owned statement lowered to an unsupported command".into(),
                ));
            }
        },
    }
    Ok(())
}

/// Routine identities of a bound stored expression in syntax order.
pub fn collect_expression_routine_references(
    expression: &crate::plan::ExpressionPlan,
) -> Result<Vec<BoundRoutineReference>, SQLError> {
    Ok(super::syntax_sites::expression_syntax_sites(expression, expression)?.routines)
}

fn mark_cte_relations_bound(body: &mut crate::plan::CTEPlanBody) {
    match body {
        crate::plan::CTEPlanBody::Query(query) => mark_query_relations_bound(query),
        crate::plan::CTEPlanBody::Command(command) => {
            match command.as_mut() {
                CommandPlan::Insert(plan) => {
                    plan.relations_bound = true;
                    plan.target_relation_bound = true;
                }
                CommandPlan::Update(plan) => {
                    plan.relations_bound = true;
                    plan.target_relation_bound = true;
                }
                CommandPlan::Delete(plan) => {
                    plan.relations_bound = true;
                    plan.target_relation_bound = true;
                }
                _ => {}
            }
            if let Some(ctes) = command.ctes_mut() {
                for cte in ctes {
                    mark_cte_relations_bound(&mut cte.body);
                }
            }
            for query in command.query_inputs_mut() {
                mark_query_relations_bound(query);
            }
            if let Some(source) = command.source_input_mut() {
                mark_source_relations_bound(source);
            }
        }
    }
}

pub(crate) fn mark_query_relations_bound(query: &mut QueryPlan) {
    query.relations_bound = true;
    for cte in &mut query.ctes {
        mark_cte_relations_bound(&mut cte.body);
    }
    match &mut query.root {
        RelationalPlan::QueryBlock(block) => {
            if let Some(source) = &mut block.from {
                mark_source_relations_bound(source);
            }
            for subquery in &mut block.subqueries {
                mark_query_relations_bound(subquery);
            }
        }
        RelationalPlan::SetOp {
            left,
            right,
            subqueries,
            ..
        } => {
            mark_query_relations_bound(left);
            mark_query_relations_bound(right);
            for subquery in subqueries {
                mark_query_relations_bound(subquery);
            }
        }
        RelationalPlan::Values { subqueries, .. } => {
            for subquery in subqueries {
                mark_query_relations_bound(subquery);
            }
        }
    }
}

fn mark_source_relations_bound(source: &mut SourcePlan) {
    match source {
        crate::plan::SourcePlan::RetainedRows(_) => {}
        SourcePlan::Join { left, right, .. } => {
            mark_source_relations_bound(left);
            mark_source_relations_bound(right);
        }
        SourcePlan::Subquery { body, .. } => mark_query_relations_bound(body),
        SourcePlan::Table { .. }
        | SourcePlan::Values { .. }
        | SourcePlan::Function { .. }
        | SourcePlan::FunctionGroup { .. } => {}
    }
}

pub mod analysis;
