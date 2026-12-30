//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Static relational row-type binding.
//!
//! This module derives source and query output schemas from plans, catalog
//! declarations, and already-bound CTE schemas. It never executes a query or
//! samples a result row, so empty, spilled, and correlated relations retain
//! the same declared `PostgreSQL` type identities as non-empty relations.

mod analysis;
pub mod catalog_sources;
mod command_scopes;
mod commands;
pub mod composite_dependencies;
mod composite_inputs;
pub mod composite_rename;
mod cte_controls;
mod ctes;
mod dependencies;
mod execution;
pub mod legacy_collations;
pub mod legacy_patterns;
mod merge_scopes;
pub(crate) mod ordered_calls;
mod preparation;
pub(crate) use preparation::analyze_event_predicate;
pub(crate) use preparation::analyze_merge_action_scopes;
pub(crate) use preparation::analyze_stored_scalar_with_work;
pub(crate) use preparation::analyze_stored_statement_output;
pub(crate) use preparation::validate_stored_rule_condition_with_work;
pub mod production;
pub use production::{
    analyze_query_plan_schema_with_control, analyze_source_plan_schema_with_control,
    bind_query_plan_schema_with_control,
};
mod projection;
mod record_fields;
mod routine_binding;
mod routine_parameters;
mod scope;
pub mod scoped_references;
mod source_schemas;
pub(crate) use source_schemas::join_condition_input;
mod sources;
pub use sources::{bind_source_plan_schema_in_scope, bind_table_function_result_schema};
pub mod statements;
mod type_resolution;
mod variable_sites;

pub use commands::{analyze_prepared_command_schema, analyze_prepared_command_schema_with_control};
pub use execution::{
    bind_query_block_for_execution, bind_query_block_for_execution_with_control,
    bind_query_block_with_sources, bind_query_block_with_sources_with_control, BoundExecutionBlock,
    ControlledExecutionBlock, ExecutionBindingOptions, ExecutionQueryBlock,
    ExecutionSourceBindings, SharedExecutionSourceBindings,
};
pub(crate) use preparation::bind_expression_plan_routines_for_storage_with_work;
pub(crate) use preparation::bind_routine_parameter_references_from;
pub use preparation::{
    analyze_column_type_transform, assign_stored_query_input_collations, bind_procedure_arguments,
    bind_routine_parameter_references_owned, infer_prepared_parameter_types,
    parameter_input_types_with_control, prepare_routine_body_inputs_owned,
    read_prepared_inputs_owned, read_procedural_inputs_owned, read_procedure_inputs_owned,
    restore_query_layouts, restore_query_layouts_owned, retain_prepared_input_metadata_owned,
    PreparedOwnedInputs, PreparedOwnedRoutineBody, ProceduralOwnedInputs,
};
pub(crate) use preparation::{
    analyze_default_inputs, analyze_routine_body_argument, analyze_routine_body_inputs,
    prepare_routine_body_inputs, read_procedure_inputs,
};
pub(crate) use preparation::{
    analyze_domain_check, analyze_row_policy, analyze_schema_expression,
    analyze_stored_expression_inputs, analyze_table_check, assign_stored_input_collations,
    inference_result_collation, read_prepared_inputs, retain_prepared_input_metadata,
    SchemaExpressionKind,
};
pub(crate) use preparation::{bind_definition_parameters, record_definition_parameters};
pub use preparation::{
    bind_executable_expression, bind_expression_plan_routines_for_storage_owned, BoundExpression,
};

#[cfg(test)]
mod tests;

pub use cte_controls::{analyze_recursive_control_step, extend_cte_generated_schema};
pub use preparation::resolve_variable_sites_owned;
pub use projection::{
    analyze_projection_output_schema, analyze_projection_output_schema_with_control,
    analyze_query_block_output_with_control, bind_projection_output_schema,
    bind_projection_output_schema_with_control, validate_query_block_expression_types,
    validate_query_block_expression_types_with_control, validate_query_block_references,
    validate_query_block_references_with_control, ProjectionSchemas,
};
pub use routine_binding::{
    bind_expression_plan_routines_for_storage, bind_query_plan_routines_for_storage,
    bind_syntax_query_plan_routines,
};
pub use routine_parameters::{bind_routine_parameter_references, RoutineParameterScope};
pub use scope::SourceScope;
pub use scope::{
    analyze_expression_plan_type, analyze_query_plan_schema,
    analyze_query_plan_schema_with_catalog, bind_expression_plan_type, bind_query_plan_schema,
};
pub use scope::{
    overlay_outer_schema, overlay_outer_schema_with_control, values_schema_in_scope,
    values_types_in_scope,
};
pub use sources::{
    analyze_source_plan_schema, bind_source_input_schema, bind_source_plan_for_execution_owned,
    bind_source_plan_schema, bind_source_plan_schema_for_execution,
    query_expression_schema_with_control, with_query_table_pseudo_columns,
    with_query_table_pseudo_columns_with_control, SourceBindingInput,
};
pub use variable_sites::{resolve_variable_sites, VariableSiteResolution};

use catalog_sources::operator_join_relation_schemas;
use cte_controls::extend_recursive_cte_binding_schema;
pub use cte_controls::hide_recursive_generated_schema;
use projection::rename_schema;
pub(crate) use sources::alias_table_schema;
use sources::JoinSchemaBinding;
use type_resolution::QueryFunctionTypeResolver;

use crate::plan::{QueryBlockPlan, QueryPlan, RelationalPlan, SourcePlan};
use crate::semantics::projection_columns;
use crate::{SQLError, SQLParam, ScalarExpr};
pub use context::BindingContext;

pub mod context;
mod rule_inputs;
use crate::ast::ColumnType;
use crate::catalog::analysis::CatalogReadView;
use crate::catalog::resolution::RelationNameResolution;
use crate::routines::RoutineResolution;
use crate::RowSchema;

#[cfg(test)]
thread_local! {
    static SOURCE_BINDINGS: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

#[derive(Clone, Copy)]
enum ScalarBindingMode {
    References,
    RoutineParameters,
    Stored,
    CompositeInputs,
}

enum RecursiveViewBinding {
    Reject,
    DeclaredColumns,
}

struct SchemaScope {
    execution_sources: Option<execution::CapturedSources>,
    collations: preparation::PendingCollations,
    catalog: CatalogReadView,
    resolution: production::BindingResolution,
    ctes: production::BindingMap<RowSchema>,
    deferred_ctes: production::BindingMap<crate::plan::RetainedCTEPlan>,
    non_returning_ctes: production::BindingNameSet,
    production: uqa_core::memory::OwnedProductionControl,
    visiting_views: production::BindingNameSet,
    recursive_view: RecursiveViewBinding,
    validate_references: bool,
    stored_expression_outer: Option<RowSchema>,
    stored_query_outputs: type_resolution::StoredQueryOutputs,
    rule_condition_event: Option<crate::ast::RuleEvent>,
    /// Native MERGE action syntax is legal in a RETURNING expression and its descendant queries.
    merge_returning: bool,
    returning_images: Option<ReturningImages>,
    /// The kind of expression under analysis at this query level, which decides where a set-returning call may appear, as `PostgreSQL`'s `p_expr_kind` does.
    set_placement: crate::semantics::sets::placement::SetPlacement,
    /// The set-returning calls analyzed so far at this query level. Two readings differ exactly when an expression analyzed between them contains one, as `PostgreSQL` compares `p_last_srf`.
    set_calls: usize,
    stored_whole_rows: crate::catalog::events::RuleRows,
    /// The parameters of the SQL routine whose body is bound, as the outermost scope: a reference that resolves into them, because no column of any query level takes its name, becomes the positional parameter it names.
    routine_parameters: Option<RoutineParameterScope>,
    /// Select reference resolution, complete stored binding, or prepared composite identity retention.
    scalar_binding: ScalarBindingMode,
    stored_call_origin: stored_routines::StoredCallOrigin,
    stored_binding_memory: Option<uqa_core::memory::MemoryReservation>,
    /// The names of a `PL/pgSQL` statement that the function's variables take, checked against what the statement can see.
    variable_sites: Option<variable_sites::VariableSites>,
    /// Keep `*` projections and `GROUP BY` output-name references as written, so a bound copy of stored syntax still corresponds to that syntax node for node.
    preserve_syntax_shape: bool,
    prepared_dependencies: Option<crate::prepared::dependencies::PreparedAnalysisDependencies>,
    composite_dependencies: Option<Vec<crate::catalog::dependencies::ObjectAddress>>,
}

fn non_returning_cte_error(name: &str) -> SQLError {
    SQLError::Unsupported(format!(
        "WITH query \"{name}\" does not have a RETURNING clause"
    ))
}

impl SchemaScope {
    fn from_context(ctes: &BindingContext) -> Result<Self, SQLError> {
        let control = uqa_core::memory::ProductionControl::uncontrolled();
        Self::from_context_with_control(ctes.copy_with_control(&control)?, &control)
    }

    fn for_analysis(ctes: &BindingContext) -> Result<Self, SQLError> {
        let control = uqa_core::memory::ProductionControl::uncontrolled();
        Self::for_analysis_with_control(ctes.copy_with_control(&control)?, &control)
    }

    fn for_catalog_analysis(catalog: CatalogReadView, resolution: RelationNameResolution) -> Self {
        let control = uqa_core::memory::ProductionControl::uncontrolled();
        Self::for_analysis_with_control(
            production::ControlledBindingContext {
                catalog,
                resolution: resolution.into(),
                ctes: production::BindingMap::new(),
                deferred_ctes: production::BindingMap::new(),
                non_returning_ctes: production::BindingNameSet::new(),
                scalar_subqueries: &[],
            },
            &control,
        )
        .expect("ordinary catalog scope construction")
    }

    fn bind_query(
        &mut self,
        routines: &dyn RoutineResolution,
        plan: &QueryPlan,
        params: &[SQLParam],
        outer: Option<&RowSchema>,
    ) -> Result<RowSchema, SQLError> {
        crate::catalog::work::inline(self.bind_query_with_work(
            routines,
            plan,
            params,
            outer,
            &mut (),
        ))
    }

    async fn bind_query_with_work<W: crate::catalog::work::Work + Send>(
        &mut self,
        routines: &dyn RoutineResolution,
        plan: &QueryPlan,
        params: &[SQLParam],
        outer: Option<&RowSchema>,
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        let previous = self.resolution.set_lookup_mode(plan.relation_lookup_mode());
        let result = self
            .bind_query_inner_with_work(routines, plan, params, outer, work)
            .await;
        self.resolution.set_lookup_mode(previous);
        result
    }

    async fn bind_query_inner_with_work<W: crate::catalog::work::Work + Send>(
        &mut self,
        routines: &dyn RoutineResolution,
        plan: &QueryPlan,
        params: &[SQLParam],
        outer: Option<&RowSchema>,
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        let previous = self.bind_cte_schemas(routines, &plan.ctes, params, outer)?;

        let result = self
            .bind_root_with_work(routines, &plan.root, params, outer, work)
            .await;
        self.restore_cte_schemas(previous);
        self.complete_query_output(routines, plan, result?)
    }

    fn complete_query_output(
        &self,
        routines: &dyn RoutineResolution,
        plan: &QueryPlan,
        output: RowSchema,
    ) -> Result<RowSchema, SQLError> {
        self.collations.validate_query(plan, routines)?;
        // Execution can receive a folded ROW value whose selectable descriptor belongs to this statement's analysis. Fresh analysis derives fields from the current scope.
        match &plan.analyzed_output {
            Some(analyzed) if !self.validate_references => {
                output.with_record_fields_from_with_control(analyzed, &self.control())
            }
            _ => Ok(output),
        }
    }

    fn bind_recursive_seed(
        &mut self,
        routines: &dyn RoutineResolution,
        plan: &QueryPlan,
        params: &[SQLParam],
        outer: Option<&RowSchema>,
    ) -> Result<RowSchema, SQLError> {
        match &plan.root {
            RelationalPlan::SetOp { left, .. } => self.bind_query(routines, left, params, outer),
            _ => self.bind_root(routines, &plan.root, params, outer),
        }
    }

    fn bind_root(
        &mut self,
        routines: &dyn RoutineResolution,
        root: &RelationalPlan,
        params: &[SQLParam],
        outer: Option<&RowSchema>,
    ) -> Result<RowSchema, SQLError> {
        crate::catalog::work::inline(self.bind_root_with_work(
            routines,
            root,
            params,
            outer,
            &mut (),
        ))
    }

    async fn bind_root_with_work<W: crate::catalog::work::Work + Send>(
        &mut self,
        routines: &dyn RoutineResolution,
        root: &RelationalPlan,
        params: &[SQLParam],
        outer: Option<&RowSchema>,
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        match root {
            RelationalPlan::QueryBlock(block) => {
                self.bind_query_block_with_work(routines, block, params, outer, work)
                    .await
            }
            RelationalPlan::SetOp { .. } => {
                preparation::set_metadata(self, routines, root, outer, params)
            }
            RelationalPlan::Values { rows, subqueries } => {
                self.bind_values_schema_with_work(routines, rows, subqueries, outer, params, work)
                    .await
            }
        }
    }

    async fn bind_query_block_with_work<W: crate::catalog::work::Work + Send>(
        &mut self,
        routines: &dyn RoutineResolution,
        block: &QueryBlockPlan,
        params: &[SQLParam],
        outer: Option<&RowSchema>,
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        let production = self.production.clone();
        let control = production.control();
        let captured_outer = outer
            .map(|schema| {
                crate::semantics::view_rewrite::bind_outer_rewrite_scope_with_control(
                    block, schema, &control,
                )
            })
            .transpose()?;
        let outer = captured_outer.as_deref();
        let source_rewrites = if block.deferred_outer_rewrites.is_empty() || block.from.is_none() {
            None
        } else {
            Some(crate::semantics::view_rewrite::resolve_outer_sources_owned(
                block.copy_for_rewrite(&control)?,
                outer,
                &mut |source, subqueries, scope| {
                    self.bind_source_input(routines, source, subqueries, params, scope)
                },
                &control,
            )?)
        };
        let block = match &source_rewrites {
            Some(query) => {
                let RelationalPlan::QueryBlock(block) = &query.root else {
                    unreachable!("retained query block")
                };
                block.as_ref()
            }
            None => block,
        };
        let source = match block.from.as_ref() {
            Some(source) => {
                self.bind_source_in_scope_with_work(
                    routines,
                    source,
                    &block.subqueries,
                    params,
                    SourceScope::new(outer),
                    work,
                )
                .await?
            }
            None => RowSchema::new_with_control(
                control.finish(Vec::new(), control.empty_reservation())?,
                &control,
            )?,
        };
        // Output analysis starts after FROM is bound. A parent waiting on a derived source has no output state to retain.
        let output = || self.bind_query_block_output(routines, block, source, params, outer, work);
        if W::MAY_SUSPEND {
            crate::construction::Read::with_constructor(control, output)?.await
        } else {
            crate::catalog::work::inline_with(output)
        }
    }

    async fn bind_query_block_output<W: crate::catalog::work::Work + Send>(
        &mut self,
        routines: &dyn RoutineResolution,
        block: &QueryBlockPlan,
        source: RowSchema,
        params: &[SQLParam],
        outer: Option<&RowSchema>,
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        let production = self.production.clone();
        let control = production.control();
        if let Some(sources) = &mut self.execution_sources {
            sources.record(block, &source, outer);
        }
        // Query-owned metadata types belong to both analysis and metadata-only binding.
        let source = analysis::with_query_source_columns_with_control(&source, block, &control)?;
        let rewritten = if block.deferred_outer_rewrites.is_empty() {
            None
        } else {
            Some(
                crate::semantics::view_rewrite::resolve_outer_rewrites_owned(
                    block.copy_for_rewrite(&control)?,
                    &source,
                    &control,
                )?,
            )
        };
        let block = match &rewritten {
            Some(query) => {
                let RelationalPlan::QueryBlock(block) = &query.root else {
                    unreachable!("retained query block")
                };
                block.as_ref()
            }
            None => block,
        };
        let expression_schema = overlay_outer_schema_with_control(&source, outer, &control)?;
        let output =
            preparation::block_metadata(self, routines, block, &source, outer, params, work)
                .await?;
        let output = analysis::with_projected_open_columns_with_control(
            &output,
            &block.projections,
            &source,
            &control,
        )?;
        if self.validate_references {
            self.validate_query_block_clauses_with_work(
                type_resolution::ValidatedSubqueries::new(routines, &block.subqueries, params)
                    .retaining(),
                block,
                &expression_schema,
                &output,
                outer,
                &mut crate::catalog::work::ReferenceWork {
                    control: &control,
                    work,
                },
            )
            .await?;
        }
        Ok(output)
    }

    fn bind_expression_type(
        &mut self,
        routines: &dyn RoutineResolution,
        expression: &ScalarExpr,
        schema: &RowSchema,
        subqueries: &[QueryPlan],
        params: &[SQLParam],
    ) -> Result<Option<ColumnType>, SQLError> {
        if let ScalarExpr::ScalarSubquery(index) | ScalarExpr::ArraySubquery(index) = expression {
            let plan = subqueries.get(*index).ok_or_else(|| {
                SQLError::Internal(format!("scalar subquery slot {index} is out of bounds"))
            })?;
            // Result typing and validation share the complete lexical row scope.
            let subquery_outer = Some(schema);
            let output = self.bind_query(routines, plan, params, subquery_outer)?;
            if matches!(expression, ScalarExpr::ArraySubquery(_)) {
                crate::semantics::scalar_subquery_target(output.columns())?;
                return Ok(output
                    .column_type(0)
                    .cloned()
                    .map(|ty| ColumnType::Array(Box::new(ty))));
            }
            return Ok(output.column_type(0).cloned());
        }
        let schema = self.with_stored_outer_internal_aliases(schema)?;
        let schema = &schema;
        let resolver =
            self.query_function_type_resolver(routines, expression, schema, subqueries, params)?;
        if self.validate_references {
            Self::validate_expression_references_with_resolver(
                self.rule_condition_event,
                routines,
                expression,
                schema,
                None,
                params,
                &resolver,
            )?;
        }
        crate::type_resolution::validate_catalog_literals(expression, schema, params, &resolver)?;
        crate::scalar_type_with_resolver(expression, schema, params, &resolver)
    }

    fn bind_projection_metadata(
        &mut self,
        routines: &dyn RoutineResolution,
        expression: &ScalarExpr,
        schema: &RowSchema,
        subqueries: &[QueryPlan],
        params: &[SQLParam],
    ) -> Result<projection::ProjectionMetadata, SQLError> {
        let schema = self.with_stored_outer_internal_aliases(schema)?;
        preparation::projection_metadata(self, routines, expression, &schema, subqueries, params)
    }

    #[expect(
        clippy::too_many_lines,
        reason = "preserves SELECT schema and row identity"
    )]
    async fn bind_source_inner_with_work<W: crate::catalog::work::Work + Send>(
        &mut self,
        routines: &dyn RoutineResolution,
        source: &SourcePlan,
        subqueries: &[QueryPlan],
        params: &[SQLParam],
        scope: SourceScope<'_>,
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        #[cfg(test)]
        if !matches!(source, SourcePlan::Table { .. }) {
            SOURCE_BINDINGS.with(|count| count.set(count.get() + 1));
        }
        let input = (!matches!(source, SourcePlan::Join { .. }))
            .then(|| scope.input_with_control(source, &self.control()))
            .transpose()?
            .flatten();
        let outer = input.as_ref();
        match source {
            SourcePlan::Table { .. } => {
                self.bind_relation_source(routines, source, params, outer, &mut |_, _, _| Ok(()))
            }
            SourcePlan::Values {
                rows,
                alias,
                column_aliases,
                internal_relation,
                internal_column_types,
                ..
            } => {
                if internal_relation.is_some()
                    && internal_column_types.iter().any(Option::is_none)
                    && !rows.is_empty()
                {
                    let inferred = self
                        .bind_values_schema_with_work(
                            routines, rows, subqueries, outer, params, work,
                        )
                        .await?;
                    if let Some(schema) = source
                        .internal_values_schema_with_control(Some(&inferred), &self.control())?
                    {
                        return Ok(schema);
                    }
                }
                if let Some(schema) =
                    source.internal_values_schema_with_control(None, &self.control())?
                {
                    return Ok(schema);
                }
                let schema = self
                    .bind_values_schema_with_work(routines, rows, subqueries, outer, params, work)
                    .await?;
                projection::rename_schema_with_control(
                    &schema,
                    column_aliases,
                    alias.as_deref(),
                    &self.control(),
                )
            }
            SourcePlan::RetainedRows(source) => Ok(source.schema().clone()),
            SourcePlan::Function { .. } => {
                self.bind_function_source(routines, source, subqueries, params, outer)
            }
            SourcePlan::FunctionGroup { .. } => {
                self.bind_function_group_source(routines, source, subqueries, params, outer)
            }
            SourcePlan::Subquery {
                body,
                alias,
                column_aliases,
                ..
            } => {
                let schema = crate::construction::retain_with(
                    self.production.control().capture().control(),
                    || self.bind_query_with_work(routines, body, params, outer, work),
                )?
                .await?;
                Ok(match source {
                    SourcePlan::Subquery {
                        captured_output: Some(relation),
                        ..
                    } => {
                        RowSchema::capture_output_with_control(&schema, *relation, &self.control())?
                    }
                    _ => match alias {
                        Some(alias) if !schema.columns_are_open(None) => {
                            alias_table_schema(&schema, alias, column_aliases, &self.control())?
                        }
                        alias => projection::rename_schema_with_control(
                            &schema,
                            column_aliases,
                            alias.as_deref(),
                            &self.control(),
                        )?,
                    },
                })
            }
            SourcePlan::Join {
                left,
                right,
                comma,
                kind,
                on,
                using,
                natural,
                alias,
                column_aliases,
                lateral,
                ..
            } => {
                let left_schema = crate::construction::retain_with(
                    self.production.control().capture().control(),
                    || {
                        self.bind_source_in_scope_with_work(
                            routines,
                            left,
                            subqueries,
                            params,
                            scope.with_names(),
                            work,
                        )
                    },
                )?
                .await?;
                let preceding = scope.right_namespace_with_control(
                    left,
                    &left_schema,
                    *kind,
                    &self.control(),
                )?;
                let right_schema = crate::construction::retain_with(
                    self.production.control().capture().control(),
                    || {
                        self.bind_source_in_scope_with_work(
                            routines,
                            right,
                            subqueries,
                            params,
                            SourceScope {
                                outer: scope.outer,
                                preceding: Some(&preceding),
                                inherited_lateral: *lateral,
                                retain_names: true,
                            },
                            work,
                        )
                    },
                )?
                .await?;
                let condition = scope.condition_with_control(&self.control())?;
                self.bind_join_output_schema(JoinSchemaBinding {
                    routines,
                    comma: *comma,
                    kind: *kind,
                    on: on.as_ref(),
                    using: using.as_ref(),
                    natural: *natural,
                    alias: alias.as_deref(),
                    column_aliases,
                    left: &left_schema,
                    right: &right_schema,
                    subqueries,
                    params,
                    outer: condition.as_ref(),
                })
            }
        }
    }
}

#[cfg(test)]
pub(crate) mod fixture;

pub mod correlation;

pub mod stored_columns;
pub mod stored_relations;
pub mod stored_routines;
pub mod stored_types;
pub mod syntax_sites;

pub mod scoped_types;
pub mod snapshot;

pub mod view_dependencies;

pub mod portals;

/// Parenthesized whole-row stars select the range table entry shared
/// by the target and its OLD and NEW aliases. Qualified stars and explicit
/// field selections use the addressed image as written.
struct ReturningImages {
    target: uqa_core::memory::Produced<String>,
    old: uqa_core::memory::Produced<String>,
    new: uqa_core::memory::Produced<String>,
}

impl ReturningImages {
    fn range<'a>(&'a self, qualifier: &'a str, input: &RowSchema) -> &'a str {
        if (qualifier == self.old.as_str() || qualifier == self.new.as_str())
            && !input
                .identities()
                .iter()
                .any(|name| name.qualifier() == Some(qualifier))
        {
            self.target.as_str()
        } else {
            qualifier
        }
    }
}
