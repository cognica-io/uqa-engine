//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Query-block validation and physical source selection.

use super::{
    ensure_select_privileges_for_query_block, expand_from_star_columns, overlay_outer_schema,
    projection_columns, run_select_without_from_output, run_single_foreign_select_output,
    run_single_table_select_output, validate_query_block_expression_types,
    validate_query_block_references, with_query_table_pseudo_columns, CTEScope, QueryBlockPlan,
    QueryOutput, QueryOutputMode, SQLError, SQLParam, ScalarExpr, SingleRelation, SourceContext,
    SourcePlan,
};
use crate::operator_tree::query::AcceleratedAccess;
use crate::query::binding::sources::{
    prepare_query_block, validate_block_set_contexts, QueryBlockRewrites, SourceBindings,
};
use crate::query::sources::block_source::{build_block_source, BlockSourceAccess};
use crate::query::statement::directional_support::{describe_scan, ScanProjection};
use uqa_sql::catalog::index::lookup::SubqueryKeys;
use uqa_sql::plan::JoinExecutionStrategy;

mod initialization;
mod joined;

#[derive(Clone, Copy)]
enum LocalInput {
    Direct,
    Qualifier,
}

#[expect(
    clippy::too_many_arguments,
    reason = "borrows the bound source tree throughout physical assembly"
)]
fn run_bound_query_block_output<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    block: &'a QueryBlockPlan,
    stmt: &'a QueryBlockPlan,
    params: &'a [SQLParam],
    ctes: &'a mut CTEScope<S>,
    output_mode: QueryOutputMode<'a>,
    source_schema: &crate::RowSchema,
    sources: Option<&SourceBindings<'_>>,
) -> Result<QueryOutput, SQLError> {
    // Binding and validation finish before row evaluation can reenter a routine.
    let (expression_schema, outer) =
        validate_bound_query_block(context, stmt, params, ctes, source_schema)?;
    if stmt.from.is_none() {
        return run_select_without_from_output(context, block, stmt, params, ctes, output_mode);
    }
    run_from_query_block(
        context,
        block,
        stmt,
        params,
        ctes,
        output_mode,
        &expression_schema,
        outer.as_ref(),
        sources,
    )
}

fn validate_bound_query_block<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    stmt: &QueryBlockPlan,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    source_schema: &crate::RowSchema,
) -> Result<(crate::RowSchema, Option<crate::RowSchema>), SQLError> {
    let outer = ctes.row_lock_outer_row().map(|row| row.schema.clone());
    let resources = context.ctes.production_resources()?;
    let expression_schema = uqa_sql::binding::query_expression_schema_with_control(
        source_schema,
        outer.as_ref(),
        &resources.control(),
    )?;
    validate_query_block_expression_types(
        context.ctes.routines,
        stmt,
        &expression_schema,
        params,
        ctes,
        &context.ctes.production_resources()?.control(),
    )?;
    validate_block_set_contexts(
        &context.relational,
        stmt,
        &expression_schema,
        params,
        ctes,
        outer.as_ref(),
    )?;
    if stmt.from.is_none() {
        if stmt
            .projections
            .iter()
            .any(|projection| matches!(projection.expr, ScalarExpr::Star))
            && outer.is_none()
        {
            return Err(SQLError::Routine {
                sqlstate: "42601".into(),
                message: "SELECT * with no tables specified is not valid".into(),
            });
        }
        validate_query_block_references(
            context.ctes.routines,
            stmt,
            &expression_schema,
            params,
            ctes,
            outer.as_ref(),
            &context.ctes.production_resources()?.control(),
        )?;
    }

    Ok((expression_schema, outer))
}

#[expect(
    clippy::too_many_arguments,
    reason = "borrows the already validated query scopes"
)]
#[expect(
    clippy::too_many_lines,
    reason = "preserves SELECT schema and row identity"
)]
fn run_from_query_block<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    block: &'a QueryBlockPlan,
    stmt: &'a QueryBlockPlan,
    params: &'a [SQLParam],
    ctes: &'a mut CTEScope<S>,
    output_mode: QueryOutputMode<'a>,
    expression_schema: &crate::RowSchema,
    outer: Option<&crate::RowSchema>,
    sources: Option<&SourceBindings<'_>>,
) -> Result<QueryOutput, SQLError> {
    let from = stmt
        .from
        .as_ref()
        .expect("FROM source checked before dispatch");
    // Set-op branches, CTEs, and derived-table bodies still need the same
    // search-aware single-table physical access path as top-level queries;
    // otherwise registry-backed predicates such as
    // `pool_positive_evidence(bayesian_match(...), knn_match(...))` fall
    // through to scalar expression evaluation.
    if let Some(range) = DirectRange::from_block(stmt, ctes) {
        let catalog = ctes.catalog_read_view()?;
        let resolution = ctes.relation_name_resolution()?;
        let name = range.name;
        if let Some((foreign_name, _)) = catalog
            .foreign_table_entry_resolved(&resolution, name)?
            .filter(|_| !range.aliased)
        {
            validate_query_block_references(
                context.ctes.routines,
                stmt,
                expression_schema,
                params,
                ctes,
                outer,
                &context.ctes.production_resources()?.control(),
            )?;
            ensure_select_privileges_for_query_block(stmt, from, ctes)?;
            return run_single_foreign_select_output(
                context,
                SingleRelation {
                    reference_name: name,
                    relation_name: &foreign_name,
                    qualifier: range.qualifier,
                },
                block,
                stmt,
                params,
                ctes,
                output_mode,
            );
        }
        if let Some((local, LocalInput::Direct)) =
            range.local_table(context, stmt, ctes, &catalog, &resolution)?
        {
            let local_table = local.canonical.as_str();
            let qualifier = local.qualifier;
            let schemaless = local.schemaless();
            if let Some(filter) = stmt.r#where.as_ref() {
                uqa_sql::semantics::text_indexes::validate_expr_text_match_fields(
                    context.text_indexes,
                    local_table,
                    filter,
                )?;
            }
            let reference_schema = if schemaless {
                schemaless_reference_schema(context, stmt, from, qualifier, outer, ctes)?
            } else {
                expression_schema.clone()
            };
            validate_query_block_references(
                context.ctes.routines,
                stmt,
                &reference_schema,
                params,
                ctes,
                outer,
                &context.ctes.production_resources()?.control(),
            )?;
            ensure_select_privileges_for_query_block(stmt, from, ctes)?;
            return run_single_table_select_output(
                context,
                super::BoundSingleRelation {
                    relation: SingleRelation {
                        reference_name: name,
                        relation_name: local_table,
                        qualifier,
                    },
                    schema: &reference_schema,
                },
                block,
                stmt,
                params,
                ctes,
                output_mode,
            );
        }
    }

    if let Some(filter) = stmt.r#where.as_ref() {
        uqa_sql::semantics::text_indexes::validate_joined_expr_text_match_fields(
            context.text_indexes,
            from,
            filter,
        )?;
    }

    let reference_schema_is_execution_defined = stmt
        .r#where
        .as_ref()
        .is_some_and(uqa_sql::semantics::contains_retrieval)
        || source_schema_is_execution_defined(context.relational.runtime, from);
    if !reference_schema_is_execution_defined {
        validate_query_block_references(
            context.ctes.routines,
            stmt,
            expression_schema,
            params,
            ctes,
            outer,
            &context.ctes.production_resources()?.control(),
        )?;
    }
    let (operator, qualifier_filters) = build_block_source(
        context,
        stmt,
        from,
        params,
        ctes,
        expression_schema,
        BlockSourceAccess::Query {
            bindings: sources,
            join_children: match &output_mode {
                QueryOutputMode::RowConsumer(consumer) => consumer.join_children(),
                _ => &[],
            },
            outer,
            membership_only: matches!(from, SourcePlan::Table { .. })
                && stmt
                    .r#where
                    .as_ref()
                    .is_some_and(uqa_sql::semantics::contains_retrieval)
                && super::table::retrieval_output(stmt, false, &output_mode)
                    == super::context::RetrievalOutput::Membership,
        },
    )?;
    let rewrite_subqueries = !stmt.deferred_outer_rewrites.is_empty();
    let (operator, rewritten) =
        crate::physical::construction::OperatorBuild::run(operator, |operator| {
            QueryBlockRewrites::resolve(
                uqa_sql::binding::ExecutionQueryBlock::borrowed(stmt),
                block,
                operator.row_schema(),
                &context.ctes.production_resources()?.control(),
            )
        })?;
    let (stmt, block) = rewritten.blocks();
    let mut rewritten_scope;
    let (operator, ctes) = if rewrite_subqueries {
        let (operator, scope) =
            crate::physical::construction::OperatorBuild::run(operator, |_| {
                let arena_resources = context.ctes.production_resources()?;
                ctes.enter_scalar_subqueries_with_control(
                    &stmt.subqueries,
                    &arena_resources.control(),
                )
            })?;
        rewritten_scope = scope;
        (operator, &mut *rewritten_scope)
    } else {
        (operator, ctes)
    };
    let (operator, (columns, physical_filter)) =
        crate::physical::construction::OperatorBuild::run(operator, |operator| {
            let source_schema = operator.row_schema().clone();
            let resources = context.ctes.production_resources()?;
            let projection_schema = uqa_sql::binding::query_expression_schema_with_control(
                &source_schema,
                outer,
                &resources.control(),
            )?;
            validate_query_block_references(
                context.ctes.routines,
                stmt,
                &projection_schema,
                params,
                ctes,
                outer,
                &context.ctes.production_resources()?.control(),
            )?;
            let physical_filter =
                context
                    .planning
                    .residual_filter(stmt, from, qualifier_filters.as_ref(), ctes)?;

            let columns = expand_from_star_columns(
                projection_columns(&stmt.projections),
                &stmt.projections,
                &source_schema,
            )?;
            Ok((columns, physical_filter))
        })?;
    crate::query::relational::output::execute_query_block_operator_output_owned(
        context.relational,
        operator,
        physical_filter,
        stmt,
        block,
        params,
        ctes,
        columns,
        output_mode,
    )
}

/// Whether a source contains an extension table function whose row shape is declared by the function result rather than by SQL metadata.
fn source_schema_is_execution_defined(
    context: crate::query::runtime::QueryRuntimeView<'_>,
    source: &SourcePlan,
) -> bool {
    match source {
        SourcePlan::Join { left, right, .. } => {
            source_schema_is_execution_defined(context, left)
                || source_schema_is_execution_defined(context, right)
        }
        SourcePlan::Function { name, binding, .. } => {
            binding.as_ref().is_none_or(|binding| binding.builtin)
                && context.has_table_function(&name.to_ascii_lowercase())
        }
        SourcePlan::FunctionGroup { functions, .. } => functions.iter().any(|function| {
            function
                .binding
                .as_ref()
                .is_none_or(|binding| binding.builtin)
                && context.has_table_function(&function.name.to_ascii_lowercase())
        }),
        SourcePlan::Subquery { body, .. } => query_schema_is_execution_defined(context, body),
        SourcePlan::RetainedRows(_) | SourcePlan::Table { .. } | SourcePlan::Values { .. } => false,
    }
}

fn query_schema_is_execution_defined(
    context: crate::query::runtime::QueryRuntimeView<'_>,
    query: &uqa_sql::plan::QueryPlan,
) -> bool {
    match &query.root {
        uqa_sql::plan::RelationalPlan::QueryBlock(block) => block
            .from
            .as_ref()
            .is_some_and(|source| source_schema_is_execution_defined(context, source)),
        uqa_sql::plan::RelationalPlan::SetOp { left, right, .. } => {
            query_schema_is_execution_defined(context, left)
                || query_schema_is_execution_defined(context, right)
        }
        uqa_sql::plan::RelationalPlan::Values { .. } => false,
    }
}

/// Bind the query-visible fields of a schemaless table from the same projection contract that constructs its document scan.
fn schemaless_reference_schema<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    statement: &QueryBlockPlan,
    source: &SourcePlan,
    qualifier: &str,
    outer: Option<&crate::RowSchema>,
    ctes: &CTEScope<S>,
) -> Result<crate::RowSchema, SQLError> {
    let columns = context
        .planning
        .column_prune(statement, source, ctes, None)?
        .and_then(|prune| prune.get(qualifier).cloned())
        .map_or_else(Vec::new, |projection| {
            projection.requested_columns().map(str::to_owned).collect()
        });
    let schema = crate::RowSchema::with_qualified_types(
        qualifier,
        columns.clone(),
        vec![None; columns.len()],
    );
    let schema = crate::RowSchema::with_wildcard_hidden_positions(&schema, 0..columns.len());
    let schema = with_query_table_pseudo_columns(&schema);
    Ok(overlay_outer_schema(&schema, outer))
}

pub fn execute_query_block_output<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    block: &'a QueryBlockPlan,
    params: &'a [SQLParam],
    ctes: &mut CTEScope<S>,
    output_mode: QueryOutputMode<'a>,
) -> Result<QueryOutput, SQLError> {
    let arena_resources = context.ctes.production_resources()?;
    let mut scoped_ctes = ctes.enter_query_block_with_control(block, &arena_resources.control())?;
    scoped_ctes.lock_identities = scoped_ctes.lock_identities.for_block(block);
    let bound = prepare_query_block(
        context.ctes.routines,
        block,
        params,
        &mut scoped_ctes,
        None,
        &arena_resources.control(),
    )?;
    let mut rewritten_scope;
    let scoped_ctes = if block.deferred_outer_rewrites.is_empty() {
        &mut *scoped_ctes
    } else {
        let arena_resources = context.ctes.production_resources()?;
        rewritten_scope = scoped_ctes.enter_scalar_subqueries_with_control(
            &bound.block.subqueries,
            &arena_resources.control(),
        )?;
        &mut *rewritten_scope
    };
    if let QueryOutputMode::RowConsumer(consumer) = &output_mode {
        scoped_ctes.measure_query_inputs(consumer.as_ref());
    }
    run_bound_query_block_output(
        context,
        block,
        &bound.block,
        params,
        scoped_ctes,
        output_mode,
        &bound.schema,
        bound.sources.as_ref(),
    )
}

struct DirectTable<'a> {
    identity: &'a uqa_core::RelationIdentity,
    definition: &'a crate::catalog::CatalogTableSnapshot,
    qualifier: &'a str,
    canonical: uqa_core::memory::Produced<String>,
}

impl DirectTable<'_> {
    fn bound<'a>(&'a self, schema: &'a crate::RowSchema) -> super::BoundSingleRelation<'a> {
        super::BoundSingleRelation {
            relation: SingleRelation {
                reference_name: &self.identity.name,
                relation_name: &self.canonical,
                qualifier: self.qualifier,
            },
            schema,
        }
    }

    fn unique_column(
        &self,
        attribute: usize,
        catalog: &crate::catalog::CatalogReadView,
    ) -> Result<bool, SQLError> {
        let Some(column) = self.definition.columns.get(attribute) else {
            return Ok(false);
        };
        uqa_sql::catalog::index::lookup::is_unique_column(
            &self.canonical,
            column,
            &self.definition.columns,
            &self.definition.keys,
            catalog.catalog_indexes(),
        )
    }

    fn supports_join_key(
        &self,
        attribute: usize,
        ordered: bool,
        catalog: &crate::catalog::CatalogReadView,
    ) -> Result<bool, SQLError> {
        if ordered
            && !self
                .definition
                .columns
                .get(attribute)
                .is_some_and(uqa_sql::catalog::index::lookup::supports_ordered_scan)
        {
            return Ok(false);
        }
        self.unique_column(attribute, catalog)
    }

    fn schemaless(&self) -> bool {
        self.definition.columns.is_empty() && !self.definition.columns_declared
    }
}

/// Execution and EXPLAIN share eligibility and the resolved range name.
struct DirectRange<'a> {
    name: &'a str,
    qualifier: &'a str,
    aliased: bool,
    include_descendants: bool,
}

impl<'a> DirectRange<'a> {
    fn from_block<S: Clone + Send + Sync + 'static>(
        stmt: &'a QueryBlockPlan,
        ctes: &CTEScope<S>,
    ) -> Option<Self> {
        Self::from_source(stmt.from.as_ref()?, ctes)
    }
    fn from_source<S: Clone + Send + Sync + 'static>(
        source: &'a SourcePlan,
        ctes: &CTEScope<S>,
    ) -> Option<Self> {
        let SourcePlan::Table {
            name,
            qualifier,
            alias,
            column_aliases,
            include_descendants,
            ..
        } = source
        else {
            return None;
        };
        // Column alias lists require a range projection to map physical fields.
        if !column_aliases.is_empty() || ctes.is_visible_cte(name) {
            return None;
        }
        Some(Self {
            name,
            qualifier: alias.as_deref().unwrap_or(qualifier),
            aliased: alias.is_some(),
            include_descendants: *include_descendants,
        })
    }

    fn local_table<S: Clone + Send + Sync + 'static>(
        self,
        context: &SourceContext<'_, S>,
        stmt: &QueryBlockPlan,
        ctes: &CTEScope<S>,
        catalog: &'a crate::catalog::CatalogReadView,
        resolution: &uqa_sql::catalog::resolution::RelationNameResolution,
    ) -> Result<Option<(DirectTable<'a>, LocalInput)>, SQLError> {
        let resources = context.ctes.production_resources()?;
        let Some(table) = self.resolved_table(ctes, catalog, resolution, resources.control())?
        else {
            return Ok(None);
        };
        if ctes.reads_command_overlay()
            && context.documents.command_overlay_holds(&table.canonical)?
        {
            return Ok(None);
        }
        if !table.schemaless() && !stmt.subqueries.is_empty() {
            if let Some(filter) = &stmt.r#where {
                if SubqueryKeys::first_in_filter(filter, &resources.control())?.is_some()
                    && !uqa_sql::semantics::contains_retrieval(filter)
                {
                    return Ok(Some((table, LocalInput::Qualifier)));
                }
            }
        }
        Ok(Some((table, LocalInput::Direct)))
    }

    fn resolved_table<S: Clone + Send + Sync + 'static>(
        self,
        ctes: &CTEScope<S>,
        catalog: &'a crate::catalog::CatalogReadView,
        resolution: &uqa_sql::catalog::resolution::RelationNameResolution,
        control: uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Option<DirectTable<'a>>, SQLError> {
        let name = self.name;
        let Some((identity, definition)) =
            catalog.table_entry_resolved_with_control(resolution, name, &control)?
        else {
            return Ok(None);
        };
        if definition.row_security.enabled
            && matches!(
                catalog.table_row_security(definition, ctes.privilege_subject()?, &control)?,
                uqa_sql::catalog::row_security::RowSecurityStatus::Enforced { .. }
            )
        {
            return Ok(None);
        }
        let table = DirectTable {
            identity,
            definition,
            qualifier: self.qualifier,
            canonical: identity.qualified_name_with_control(&control)?,
        };
        if catalog
            .hierarchy_scan_tables(resolution, name, self.include_descendants)?
            .len()
            > 1
        {
            return Ok(None);
        }
        Ok(Some(table))
    }
}

/// Plans can outlive the unique index behind a single match. A nonunique
/// index can provide the same order without the same cardinality guarantee.
/// EXPLAIN and execution resolve that guarantee against the current range.
pub(in crate::query) fn resolve_join_strategy(
    strategy: JoinExecutionStrategy,
    available: impl FnOnce(usize, bool) -> Result<bool, SQLError>,
) -> Result<JoinExecutionStrategy, SQLError> {
    use JoinExecutionStrategy::{HashBuildLeft, Merge, NestedLoop};
    let (key, alternative) = match strategy {
        NestedLoop {
            unique_column: Some(key),
        } => (
            key,
            NestedLoop {
                unique_column: None,
            },
        ),
        Merge { ordered_column } => (ordered_column, HashBuildLeft),
        _ => return Ok(strategy),
    };
    Ok(
        if available(usize::from(key), matches!(strategy, Merge { .. }))? {
            strategy
        } else {
            alternative
        },
    )
}

pub(in crate::query) fn unique_right_key<S: Clone + Send + Sync + 'static>(
    source: &SourcePlan,
    attribute: usize,
    ordered: bool,
    ctes: &CTEScope<S>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let Some(range) = DirectRange::from_source(source, ctes) else {
        return Ok(false);
    };
    let catalog = ctes.catalog_read_view()?;
    let resolution = ctes.relation_name_resolution()?;
    let Some(table) = range.resolved_table(ctes, &catalog, &resolution, *control)? else {
        return Ok(false);
    };
    table.supports_join_key(attribute, ordered, &catalog)
}

/// Resolve the same physical index as the single-table reader. Visibility
/// discounts apply only if this declaration can supply the projected row.
pub fn index_covers_scan<S: Clone + Send + Sync + 'static>(
    reads: &dyn crate::query::table_read::QueryTableAccess,
    block: &QueryBlockPlan,
    field: &str,
    projections: &uqa_sql::plan::source_projection::ColumnPrune,
    ctes: &CTEScope<S>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<bool, SQLError> {
    let Some(range) = DirectRange::from_block(block, ctes) else {
        return Ok(false);
    };
    let Some(projection) = projections.get(range.qualifier) else {
        return Ok(false);
    };
    let catalog = ctes.catalog_read_view()?;
    let resolution = ctes.relation_name_resolution()?;
    let Some(table) = range.resolved_table(ctes, &catalog, &resolution, *control)? else {
        return Ok(false);
    };
    if table.schemaless() {
        return Ok(false);
    }
    let mut fields = uqa_core::memory::ProductionVec::new(*control);
    for column in table
        .definition
        .columns
        .iter()
        .filter(|column| projection.contains(&column.name))
    {
        fields.push_produced(control.copy_text(&column.name)?)?;
    }
    let fields = fields.finish()?;
    Ok(crate::query::table_read::field_projection(
        reads,
        &table.canonical,
        table.definition,
        field,
        &fields,
        ctes,
        control,
    )?
    .is_some_and(|(_, covered)| covered))
}

/// Capture the selected input and its output expressions without executing it.
pub(crate) fn describe_access<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    plan: &uqa_sql::plan::QueryPlan,
    params: &[SQLParam],
    ctes: &mut CTEScope<S>,
    settings: &uqa_sql::explain::ExplainSettings,
    control: &uqa_core::memory::ProductionControl<'_>,
    physical: &mut uqa_sql::result::ExplainPhysicalPlan,
) -> Result<(), SQLError> {
    let uqa_sql::plan::RelationalPlan::QueryBlock(block) = &plan.root else {
        return Ok(());
    };
    if block.is_result_projection() {
        if settings.verbose {
            physical.result_output =
                Some(crate::catalog::projection::ScanExpressions::result_output(
                    context.ctes.functions,
                    &ctes.catalog_read_view()?,
                    &ctes.relation_name_resolution()?,
                    block,
                    control,
                )?);
        }
    } else if plan.ctes.is_empty() {
        if let Some(source @ SourcePlan::Join { .. }) = block.from.as_ref() {
            physical.join_inputs =
                joined::describe(context, block, source, params, ctes, settings, control)?;
            return Ok(());
        }
        let Some((mut scan, path)) = relation_scan(
            context,
            block,
            params,
            ctes,
            settings,
            !block.subqueries.is_empty(),
            control,
        )?
        else {
            return Ok(());
        };
        if matches!(path, LocalInput::Qualifier) {
            let Some(inputs) =
                initialization::describe(context, block, params, ctes, settings, control)?
            else {
                return Ok(());
            };
            scan.initialization = Some(inputs);
        }
        physical.scan = Some(scan);
    }
    Ok(())
}

/// Describe a base relation using the executable block and its selected SQL
/// namespace. Source preparation never opens a result stream.
fn relation_scan<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    block: &uqa_sql::plan::QueryBlockPlan,
    params: &[SQLParam],
    ctes: &mut CTEScope<S>,
    settings: &uqa_sql::explain::ExplainSettings,
    qualify_targets: bool,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<(uqa_sql::result::explain::RelationScan, LocalInput)>, SQLError> {
    let Some(range) = DirectRange::from_block(block, ctes) else {
        return Ok(None);
    };
    let catalog = ctes.catalog_read_view()?;
    let resolution = ctes.relation_name_resolution()?;
    let Some((local, path)) = range.local_table(context, block, ctes, &catalog, &resolution)?
    else {
        return Ok(None);
    };
    if local.schemaless()
        || block
            .r#where
            .as_ref()
            .is_some_and(uqa_sql::semantics::contains_retrieval)
    {
        return Ok(None);
    }
    let mut scope = ctes.enter_query_block_with_control(block, control)?;
    scope.lock_identities = scope.lock_identities.for_block(block);
    let bound = prepare_query_block(
        context.ctes.routines,
        block,
        params,
        &mut scope,
        None,
        control,
    )?;
    let schema =
        uqa_sql::binding::query_expression_schema_with_control(&bound.schema, None, control)?;
    let stmt = &bound.block;
    let selection = match path {
        LocalInput::Direct => {
            selected_access(context, stmt, &local, params, &scope, &schema, control)?
        }
        LocalInput::Qualifier => {
            initialization::select(context, stmt, &local, params, &scope, &schema, control)?
        }
    };
    let Some(selected) = selection else {
        return Ok(None);
    };
    let mut expressions = crate::catalog::projection::ScanExpressions::new(
        context.ctes.functions,
        &catalog,
        &resolution,
        crate::catalog::projection::ScanSource {
            schema: &schema,
            block: stmt,
            canonical: &local.canonical,
            qualifier: local.qualifier,
            definition: local.definition,
        },
        settings.verbose,
    );
    if matches!(path, LocalInput::Qualifier) {
        expressions.initialize_scalars(stmt.subqueries.len());
    }
    let (condition, filter) =
        initialization::conditions(stmt, &expressions, selected.key.as_ref(), control)?;
    let access = selected.access;
    let description = describe_scan(
        context.ctes.routines,
        stmt,
        params,
        &scope,
        *control,
        ScanProjection {
            expressions,
            qualify_targets,
            settings,
            schema: &schema,
            ordered: access.is_ordered(),
            ordered_distinct: selected.ordered_distinct,
            index_columns: selected
                .index_columns
                .as_deref()
                .filter(|_| access.is_index_only())
                .map(Vec::as_slice),
        },
    )?;
    Ok(Some((
        uqa_sql::result::explain::RelationScan {
            sort_keys: description.sort_keys,
            presorted_key: description.presorted_key,
            reduction: description.reduction,
            targets: description.targets,
            layout: description.layout,
            relation: control.copy_text(&local.identity.name)?,
            schema: control.copy_text(&local.identity.schema)?,
            alias: control.copy_text(local.qualifier)?,
            access,
            index_columns: selected.index_columns,
            children: None,
            condition,
            filter,
            initialization: None,
        },
        path,
    )))
}

struct SelectedAccess {
    key: Option<initialization::ScanKey>,
    ordered_distinct: bool,
    access: uqa_sql::result::explain::ScanAccess,
    /// Costing needs the key even when the scan must read the heap.
    index_columns: Option<uqa_core::memory::Produced<Vec<String>>>,
}

impl SelectedAccess {
    fn sequential() -> Self {
        Self {
            key: None,
            access: uqa_sql::result::explain::ScanAccess::Sequential,
            ordered_distinct: false,
            index_columns: None,
        }
    }
}

fn selected_access<S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'_, S>,
    stmt: &QueryBlockPlan,
    local: &DirectTable<'_>,
    params: &[SQLParam],
    ctes: &CTEScope<S>,
    schema: &crate::RowSchema,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<SelectedAccess>, SQLError> {
    use super::{context::RetrievalOutput, table, AccessPathPlan};
    use uqa_sql::result::explain::ScanAccess;
    let table = local.canonical.as_str();
    let reads = context.scans.tables;
    let table_state = reads.table(table)?;
    let bound = local.bound(schema);
    let input = stmt
        .r#where
        .as_ref()
        .filter(|_| stmt.access.uses_operator_tree())
        .map(|filter| {
            let output = if matches!(stmt.access, AccessPathPlan::Bitmap) {
                RetrievalOutput::Bitmap
            } else {
                RetrievalOutput::CompleteScores
            };
            (filter, output)
        });
    let Some(candidate) =
        table::select_access(context, stmt, bound, local.definition, params, ctes, input)?
    else {
        return Ok(Some(SelectedAccess::sequential()));
    };
    let ordered_distinct =
        matches!(candidate, table::TableAccess::Ordered(_)) && stmt.distinct_scan_key().is_some();
    let mut condition = None;
    let (key, ordered, direction, filter) = match &candidate {
        table::TableAccess::Ordered(range) => (
            crate::query::table_read::ScanIndex::Field(range.key),
            true,
            range.direction(),
            stmt.r#where.as_ref(),
        ),
        table::TableAccess::Accelerated(AcceleratedAccess::Equality(probe)) => {
            if probe.physical.is_none() {
                condition = Some(initialization::ScanKey::Equality(
                    control.copy_text(&probe.field)?,
                ));
            }
            (
                crate::query::table_read::ScanIndex::Owner(probe.owner),
                false,
                crate::PhysicalScanDirection::default(),
                stmt.r#where.as_ref(),
            )
        }
        table::TableAccess::Accelerated(AcceleratedAccess::Tree(tree)) => {
            let Some(access) = table::DirectIndex::selected(tree) else {
                return Ok(None);
            };
            let traversal =
                access.traversal(context, stmt, params, ctes, schema, local.definition)?;
            let ordered = traversal == table::IndexTraversal::Ordered
                && table::identities_follow_keys(table_state.as_ref())?;
            (
                access.key,
                ordered,
                crate::PhysicalScanDirection::default(),
                None,
            )
        }
    };
    let (fields, _) = table::read_projection(context, stmt, bound, ctes, local.definition, filter)?;
    let Some(index) = reads.index_projection(table, local.definition, key, &fields, control)?
    else {
        return Ok(None);
    };
    if matches!(stmt.access, AccessPathPlan::Bitmap) {
        return Ok(Some(SelectedAccess {
            key: condition,
            access: ScanAccess::Bitmap { name: index.name },
            ordered_distinct: false,
            index_columns: None,
        }));
    }
    let index_only = index.covers
        && crate::query::table_read::can_project_index(
            reads,
            table,
            &table_state,
            &fields,
            ctes.lock_identities.emit,
        )?;
    Ok(Some(SelectedAccess {
        access: ScanAccess::Index {
            name: index.name,
            index_only,
            ordered,
            direction,
        },
        key: condition,
        index_columns: Some(index.columns),
        ordered_distinct,
    }))
}
