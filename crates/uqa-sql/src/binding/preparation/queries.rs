//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Query analysis follows `PostgreSQL`'s source, target, clause, and coercion order.

use crate::binding::preparation::{LiteralInput, SchemaContext};

use super::super::{analysis, overlay_outer_schema_with_control};
use super::ownership::AnalysisVec;

mod grouped_targets;
mod scalar_returns;
use super::{
    error, ColumnType, ExpressionType, Preparation, QueryOutput, QueryPlan, RowSchema, SQLError,
    ScalarExpr,
};
use crate::catalog::work::{inline, ReferenceWork, Work};
use crate::plan::{QueryBlockPlan, RelationalPlan};
use crate::semantics::sets::placement::SetPlacement;

#[cfg(test)]
thread_local! {
    pub(crate) static BLOCK_ANALYSES: std::cell::Cell<usize> = const { std::cell::Cell::new(0) };
}

/// The schema already selected for this occurrence, or the child that still needs analysis.
pub(super) enum ScalarQueryInput<'q> {
    Bound(RowSchema),
    Query(&'q QueryPlan),
}

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) fn scalar_query_schema(
        &mut self,
        index: usize,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<RowSchema, SQLError> {
        inline(self.scalar_query_schema_with_work(index, input, subqueries, &mut ()))
    }

    pub(super) async fn scalar_query_schema_with_work<W: Work + Send>(
        &mut self,
        index: usize,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        match self.scalar_query_input(index, input, subqueries)? {
            ScalarQueryInput::Bound(schema) => Ok(schema),
            ScalarQueryInput::Query(query) => self.analyze_scalar_query(query, input, work).await,
        }
    }

    pub(super) fn scalar_query_input<'q>(
        &self,
        index: usize,
        input: &RowSchema,
        subqueries: &'q [QueryPlan],
    ) -> Result<ScalarQueryInput<'q>, SQLError> {
        if let Some(schema) = self
            .bound_condition_queries
            .and_then(|queries| queries.get(index, input, subqueries))
        {
            return Ok(ScalarQueryInput::Bound(schema.clone()));
        }
        let query = subqueries
            .get(index)
            .ok_or_else(|| error("XX000", "scalar subquery slot is outside its plan".into()))?;
        if let Some((completed, schema)) = &self.parameters.completed_scalar_input {
            if *completed == super::ownership::AnalysisIdentity::from(query) {
                return Ok(ScalarQueryInput::Bound(schema.clone()));
            }
        }
        Ok(ScalarQueryInput::Query(query))
    }

    pub(super) async fn analyze_scalar_query<W: Work + Send>(
        &mut self,
        query: &QueryPlan,
        input: &RowSchema,
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        crate::catalog::work::nested!(
            W::MAY_SUSPEND,
            self.scope.control(),
            self.query_with_work(query, Some(input), work)
        )
    }

    pub(super) fn query(
        &mut self,
        plan: &QueryPlan,
        outer: Option<&RowSchema>,
    ) -> Result<RowSchema, SQLError> {
        inline(self.query_with_work(plan, outer, &mut ()))
    }

    pub(super) async fn query_with_work<W: Work + Send>(
        &mut self,
        plan: &QueryPlan,
        outer: Option<&RowSchema>,
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        if plan.forwarded_scalar_input().is_some() {
            return self.scalar_return_schema(plan, outer, work).await;
        }
        let output = self
            .query_output_with_work(plan, outer, false, work)
            .await?;
        self.output_schema(plan, &output)
    }

    fn output_schema(&self, plan: &QueryPlan, output: &QueryOutput) -> Result<RowSchema, SQLError> {
        self.parameters
            .query_output_schema(plan)
            .cloned()
            .map_or_else(|| output.schema(&self.scope.control()), Ok)
    }

    pub(super) fn query_output(
        &mut self,
        plan: &QueryPlan,
        outer: Option<&RowSchema>,
        preserve_unknown: bool,
    ) -> Result<QueryOutput, SQLError> {
        inline(self.query_output_with_work(plan, outer, preserve_unknown, &mut ()))
    }

    async fn query_output_with_work<W: Work + Send>(
        &mut self,
        plan: &QueryPlan,
        outer: Option<&RowSchema>,
        preserve_unknown: bool,
        work: &mut W,
    ) -> Result<QueryOutput, SQLError> {
        let saved = self.enter_query(Some(plan), outer)?;
        let result = self
            .query_level_output(plan, outer, preserve_unknown, work)
            .await;
        self.leave_query(saved);
        result
    }

    // Inline VALUES in FROM is a query level even when lowering elided the
    // QueryPlan wrapper. Its local and correlated inputs have different owners.
    pub(super) fn enter_query(
        &mut self,
        plan: Option<&QueryPlan>,
        outer: Option<&RowSchema>,
    ) -> Result<(SetPlacement, usize, bool), SQLError> {
        if let Some(levels) = self.schema_expression.aggregate_levels() {
            levels.enter_query(plan, outer, self.scope.set_placement, &self.scope.control())?;
        }
        Ok(self.enter_query_level())
    }

    pub(super) fn leave_query(&mut self, saved: (SetPlacement, usize, bool)) {
        self.restore_query_level(saved);
        if let Some(levels) = self.schema_expression.aggregate_levels() {
            levels.leave_query();
        }
    }

    async fn query_level_output<W: Work + Send>(
        &mut self,
        plan: &QueryPlan,
        outer: Option<&RowSchema>,
        preserve_unknown: bool,
        work: &mut W,
    ) -> Result<QueryOutput, SQLError> {
        let lookup = self
            .scope
            .resolution
            .set_lookup_mode(plan.relation_lookup_mode());
        let result = async {
            use super::aggregate_levels::QueryField;
            if let Some(levels) = self.schema_expression.aggregate_levels() {
                levels.replace_field(QueryField::CTEList);
            }
            let previous = self.ctes(&plan.ctes, outer)?;
            if let Some(levels) = self.schema_expression.aggregate_levels() {
                // Set operands and VALUES rows are stored in the analyzed query's range table.
                let field = match &plan.root {
                    RelationalPlan::QueryBlock(_) => QueryField::TargetList,
                    RelationalPlan::Values { .. } | RelationalPlan::SetOp { .. } => {
                        QueryField::RangeTable
                    }
                };
                levels.replace_field(field);
            }
            let result = self
                .root_with_work(&plan.root, outer, preserve_unknown, work)
                .await;
            self.scope.restore_cte_schemas(previous);
            let output = result?;
            self.parameters
                .collations
                .validate_query(plan, self.routines)?;
            for value in &output.types {
                value.derivation.validate_in(self.routines.enum_labels())?;
            }
            self.parameters.retain_query_output(plan, &output)?;
            Ok(output)
        }
        .await;
        self.scope.resolution.set_lookup_mode(lookup);
        result
    }

    pub(super) fn root(
        &mut self,
        root: &RelationalPlan,
        outer: Option<&RowSchema>,
        preserve_unknown: bool,
    ) -> Result<QueryOutput, SQLError> {
        inline(self.root_with_work(root, outer, preserve_unknown, &mut ()))
    }

    async fn root_with_work<W: Work + Send>(
        &mut self,
        root: &RelationalPlan,
        outer: Option<&RowSchema>,
        preserve_unknown: bool,
        work: &mut W,
    ) -> Result<QueryOutput, SQLError> {
        match root {
            RelationalPlan::QueryBlock(block) => {
                self.block(block, outer, preserve_unknown, work).await
            }
            RelationalPlan::Values { rows, subqueries } => {
                self.values_with_work(rows, subqueries, outer, work).await
            }
            RelationalPlan::SetOp {
                kind,
                all,
                left,
                right,
                order_by,
                limit,
                offset,
                subqueries,
                ..
            } => {
                let mut left_output = self.set_operand_with_work(left, outer, work).await?;
                let mut right_output = self.set_operand_with_work(right, outer, work).await?;
                left_output.retain_set_operand_names(left)?;
                right_output.retain_set_operand_names(right)?;
                let owner = self.scope.control().capture();
                let control = owner.control();
                let unknowns = |output: &QueryOutput| -> Result<AnalysisVec<usize>, SQLError> {
                    let mut positions = AnalysisVec::new(&control);
                    for (index, value) in output.types.iter().enumerate() {
                        if value.is_sql_unknown() {
                            positions.push(index, &control)?;
                        }
                    }
                    Ok(positions)
                };
                let left_unknowns = unknowns(&left_output)?;
                let right_unknowns = unknowns(&right_output)?;
                let output = self.set_output(left_output, right_output, *kind, *all)?;
                self.parameters
                    .retain_set_operand_coercions(left, &left_unknowns, &output)?;
                self.parameters
                    .retain_set_operand_coercions(right, &right_unknowns, &output)?;
                self.set_ordering(order_by, &output, subqueries)?;
                let input = overlay_outer_schema_with_control(
                    &RowSchema::empty_with_control(&control)?,
                    outer,
                    &control,
                )?;
                self.slice(limit.as_deref(), offset.as_deref(), &input, subqueries)?;
                Ok(output)
            }
        }
    }

    async fn set_operand_with_work<W: Work + Send>(
        &mut self,
        operand: &QueryPlan,
        outer: Option<&RowSchema>,
        work: &mut W,
    ) -> Result<QueryOutput, SQLError> {
        if W::MAY_SUSPEND {
            let owner = self.scope.control().capture();
            crate::construction::retain_with(owner.control(), || {
                self.query_output_with_work(operand, outer, true, work)
            })?
            .await
        } else {
            self.query_output(operand, outer, true)
        }
    }

    pub(super) fn set_output(
        &mut self,
        mut left: QueryOutput,
        right: QueryOutput,
        kind: crate::ast::SetOpKind,
        all: bool,
    ) -> Result<QueryOutput, SQLError> {
        if left.types.len() != right.types.len() {
            return Err(error(
                "42601",
                format!(
                    "each {} query must have the same number of columns",
                    match kind {
                        crate::ast::SetOpKind::Union => "UNION",
                        crate::ast::SetOpKind::Intersect => "INTERSECT",
                        crate::ast::SetOpKind::Except => "EXCEPT",
                    }
                ),
            ));
        }
        let allow_indeterminate = matches!((kind, all), (crate::ast::SetOpKind::Union, true));
        for (left, right) in left.types.iter_mut().zip(right.types) {
            let mut values = [
                std::mem::replace(left, ExpressionType::resolved(None)),
                right,
            ];
            let ty = self.common(
                crate::type_resolution::CommonTypeContext::set_operation(kind),
                &mut values,
            )?;
            if let Some(target) = &ty {
                for value in &mut values {
                    value.derivation = value.derivation.coerce(value.ty.as_deref(), target);
                }
            }
            let mut result = ExpressionType::combined_owned(ty, &values);
            let oid = result
                .derivation
                .common_oid(allow_indeterminate, self.routines.enum_labels())?;
            if !allow_indeterminate {
                if let Some(ty) = &result.ty {
                    crate::type_resolution::ComparisonSupport::Equality
                        .require_in_catalog(ty, self.routines)?;
                }
            }
            // An enclosing set operation receives an output column, not an explicit leaf expression.
            result.derivation = crate::catalog::collations::derivation::Derivation::implicit(oid);
            result.record_fields = super::super::record_fields::common_fields(
                values.iter().map(|value| value.record_fields.as_ref()),
            );
            result
                .record_descriptor
                .clone_from(&values[0].record_descriptor);
            *left = result;
        }
        left.key_origins.clear();
        let control = left.control.control();
        left.set_sources
            .reserve(right.set_sources.len(), &control)?;
        for source in right.set_sources {
            left.set_sources.push(source, &control)?;
        }
        Ok(left)
    }

    async fn block<W: Work + Send>(
        &mut self,
        block: &QueryBlockPlan,
        outer: Option<&RowSchema>,
        preserve_unknown: bool,
        work: &mut W,
    ) -> Result<QueryOutput, SQLError> {
        let captured_outer = outer
            .map(|schema| {
                crate::semantics::view_rewrite::bind_outer_rewrite_scope_with_control(
                    block,
                    schema,
                    &self.scope.control(),
                )
            })
            .transpose()?;
        let outer = captured_outer.as_deref();
        let repeated = block
            .from
            .as_ref()
            .map(|source| {
                crate::semantics::view_rewrite::ranges::repeated(
                    source,
                    outer,
                    &self.scope.control(),
                )
            })
            .transpose()?
            .unwrap_or(false);
        if !block.deferred_outer_rewrites.is_empty() || grouped_targets::expands(block) || repeated
        {
            return self
                .rewritten_block(block, outer, preserve_unknown, repeated, work)
                .await;
        }
        self.analyzed_block(block, outer, preserve_unknown, work)
            .await
    }

    async fn analyzed_block<W: Work + Send>(
        &mut self,
        block: &QueryBlockPlan,
        outer: Option<&RowSchema>,
        preserve_unknown: bool,
        work: &mut W,
    ) -> Result<QueryOutput, SQLError> {
        let source = match &block.from {
            Some(source) => {
                let previous = self.enter_placement(SetPlacement::FromSubquery);
                let result = self
                    .source_in_scope_with_work(
                        source,
                        &block.subqueries,
                        crate::binding::SourceScope::new(outer),
                        work,
                    )
                    .await;
                self.restore_placement(previous);
                result?
            }
            None => RowSchema::empty_with_control(&self.scope.control())?,
        };
        let source = analysis::with_query_source_columns_with_control(
            &source,
            block,
            &self.scope.control(),
        )?;
        if let Some(from) = &block.from {
            self.parameters.retain_source_schema(from, &source)?;
        }
        self.scoped_block_output(block, &source, outer, preserve_unknown, work)
            .await
    }

    async fn rewritten_block<W: Work + Send>(
        &mut self,
        original: &QueryBlockPlan,
        outer: Option<&RowSchema>,
        preserve_unknown: bool,
        repeated: bool,
        work: &mut W,
    ) -> Result<QueryOutput, SQLError> {
        if let Some(block) = self.parameters.take_rewritten_block(original) {
            let RelationalPlan::QueryBlock(rewritten) = &block.root else {
                unreachable!("rewritten query block");
            };
            let result = self
                .analyzed_block(rewritten, outer, preserve_unknown, work)
                .await;
            self.parameters.retain_rewritten_block(original, block)?;
            return result;
        }
        // Namespace discovery precedes identity-based input analysis. No constants or call selections may refer to temporary rewrite copies.
        let params = self.parameters.values()?;
        let owner = self.scope.control().capture();
        let control = owner.control();
        let (block, workspace) = original.copy_for_replacement(&control)?;
        let block = if repeated {
            crate::semantics::view_rewrite::ranges::select(
                block,
                outer,
                &mut |source| {
                    let crate::plan::SourcePlan::Table { name, .. } = source else {
                        unreachable!()
                    };
                    if self.scope.ctes.get(name).is_some()
                        || self.scope.deferred_ctes.contains_key(name)
                    {
                        return Ok(None);
                    }
                    let mode = source.relation_lookup_mode(self.scope.resolution.lookup_mode());
                    let previous = self.scope.resolution.set_lookup_mode(mode);
                    let result = self.scope.catalog.relation_row_type_with_control(
                        &self.scope.resolution,
                        name,
                        &control,
                    );
                    self.scope.resolution.set_lookup_mode(previous);
                    result
                },
                &control,
            )?
        } else {
            block
        };
        let block = crate::semantics::view_rewrite::resolve_outer_sources_owned(
            block,
            outer,
            &mut |source, subqueries, scope| {
                self.scope
                    .bind_source_input(self.routines, source, subqueries, &params, scope)
            },
            &control,
        )?;
        let RelationalPlan::QueryBlock(query) = &block.root else {
            unreachable!("rewritten query block");
        };
        let source = query
            .from
            .as_ref()
            .map(|source| {
                self.scope
                    .bind_source(self.routines, source, &query.subqueries, &params, outer)
            })
            .transpose()?
            .unwrap_or_default();
        let block = crate::semantics::view_rewrite::ranges::whole_rows(block, &source, &control)?;
        let block =
            crate::semantics::view_rewrite::resolve_outer_rewrites_owned(block, &source, &control)?;
        let block = self.grouped_targets(block, &source, outer, work).await?;
        let RelationalPlan::QueryBlock(query) = &block.root else {
            unreachable!("rewritten query block");
        };
        let result = self
            .analyzed_block(query, outer, preserve_unknown, work)
            .await;
        self.parameters
            .retain_rewritten_block(original, workspace.finish(block))?;
        result
    }

    pub(super) async fn block_with_source<W: Work + Send>(
        &mut self,
        block: &QueryBlockPlan,
        source: &RowSchema,
        outer: Option<&RowSchema>,
        preserve_unknown: bool,
        work: &mut W,
    ) -> Result<QueryOutput, SQLError> {
        let captured_outer = outer
            .map(|schema| {
                crate::semantics::view_rewrite::bind_outer_rewrite_scope_with_control(
                    block,
                    schema,
                    &self.scope.control(),
                )
            })
            .transpose()?;
        let outer = captured_outer.as_deref();
        if block.deferred_outer_rewrites.is_empty() && !grouped_targets::expands(block) {
            return self
                .scoped_block_output(block, source, outer, preserve_unknown, work)
                .await;
        }
        let owner = self.scope.control().capture();
        let control = owner.control();
        let (rewritten, workspace) = block.copy_for_replacement(&control)?;
        let rewritten = crate::semantics::view_rewrite::resolve_outer_rewrites_owned(
            rewritten, source, &control,
        )?;
        let rewritten = self.grouped_targets(rewritten, source, outer, work).await?;
        let RelationalPlan::QueryBlock(query) = &rewritten.root else {
            unreachable!("rewritten query block");
        };
        let result = self
            .scoped_block_output(query, source, outer, preserve_unknown, work)
            .await;
        self.parameters
            .retain_rewritten_block(block, workspace.finish(rewritten))?;
        result
    }

    async fn scoped_block_output<W: Work + Send>(
        &mut self,
        block: &QueryBlockPlan,
        source: &RowSchema,
        outer: Option<&RowSchema>,
        preserve_unknown: bool,
        work: &mut W,
    ) -> Result<QueryOutput, SQLError> {
        let enclosing = self.enter_query_level();
        let previous_source = self
            .schema_expression
            .aggregate_levels()
            .and_then(|levels| levels.replace_source(Some(source.clone())));
        let result = self
            .block_level_output(block, source, outer, preserve_unknown, work)
            .await;
        self.restore_query_level(enclosing);
        if let Some(levels) = self.schema_expression.aggregate_levels() {
            levels.replace_source(previous_source);
        }
        result
    }

    fn block_input(
        &self,
        source: &RowSchema,
        outer: Option<&RowSchema>,
    ) -> Result<RowSchema, SQLError> {
        let input = overlay_outer_schema_with_control(source, outer, &self.scope.control())?;
        self.scope.with_stored_outer_internal_aliases(&input)
    }

    async fn block_level_output<W: Work + Send>(
        &mut self,
        block: &QueryBlockPlan,
        source: &RowSchema,
        outer: Option<&RowSchema>,
        preserve_unknown: bool,
        work: &mut W,
    ) -> Result<QueryOutput, SQLError> {
        #[cfg(test)]
        BLOCK_ANALYSES.with(|count| count.set(count.get() + 1));
        let input = self.block_input(source, outer)?;
        if let Some(levels) = self.schema_expression.aggregate_levels() {
            levels.grouped_outputs(block, &input, outer, &self.scope.control())?;
        }
        let mut output = self
            .projections_with_work(&block.projections, source, &input, &block.subqueries, work)
            .await?;
        self.query_predicates(block, &input)?;
        let owner = self.scope.control().capture();
        let control = owner.control();
        let projected = output.schema(&control)?;
        let mut input_work = ReferenceWork {
            control: &control,
            work,
        };
        for order in &block.order_by {
            input_work.checkpoint().await?;
            let value = self
                .alias_expression_with_work(
                    &order.expr,
                    &output,
                    (&projected, &input),
                    &block.subqueries,
                    "ORDER BY",
                    input_work.work,
                )
                .await?;
            if let Some(ty) = &value.ty {
                crate::type_resolution::ComparisonSupport::ordering(order.descending)
                    .require_in_catalog(ty, self.routines)?;
            }
            self.query_key(&order.expr, value.derivation, block, &input)?;
        }
        let grouping_inputs = self
            .grouping_inputs(block, source, &input, outer, &projected, input_work.work)
            .await?;
        for expression in &block.distinct_on {
            input_work.checkpoint().await?;
            let value = self
                .alias_expression_with_work(
                    expression,
                    &output,
                    (&projected, &input),
                    &block.subqueries,
                    "DISTINCT ON",
                    input_work.work,
                )
                .await?;
            if let Some(ty) = &value.ty {
                crate::type_resolution::ComparisonSupport::Equality
                    .require_in_catalog(ty, self.routines)?;
            }
            self.query_key(expression, value.derivation, block, &input)?;
        }
        if block.distinct && block.distinct_on.is_empty() {
            for (position, value) in output.types.iter().enumerate() {
                input_work.checkpoint().await?;
                if let Some(ty) = &value.ty {
                    crate::type_resolution::ComparisonSupport::Equality
                        .require_in_catalog(ty, self.routines)?;
                }
                if let Some(origin) = output.key_origin(position) {
                    self.parameters.collations.require_key_at(origin);
                }
            }
        }
        self.slice(
            block.limit.as_ref(),
            block.offset.as_ref(),
            &input,
            &block.subqueries,
        )?;
        self.query_windows(block, &input)?;
        crate::semantics::grouping_sets::validate_grouped_expressions_with_inputs(
            self.routines,
            block,
            &input,
            outer,
            &self.parameters.values()?,
            grouping_inputs.iter().copied(),
            &mut input_work,
        )
        .await?;
        self.parameters
            .retain_distinct_grouping(block, &input, outer)?;
        if !preserve_unknown {
            self.resolve_targets(&mut output)?;
        }
        for clause in &block.locking {
            clause.validate(&control)?;
        }
        Ok(output)
    }

    fn query_predicates(
        &mut self,
        block: &QueryBlockPlan,
        input: &RowSchema,
    ) -> Result<(), SQLError> {
        for (placement, predicate) in [
            (SetPlacement::Where, &block.r#where),
            (SetPlacement::Having, &block.having),
        ] {
            if let Some(predicate) = predicate {
                self.in_placement(placement, |analysis| {
                    analysis.require_boolean(
                        predicate,
                        input,
                        &block.subqueries,
                        placement.clause(),
                    )
                })?;
            }
        }
        Ok(())
    }

    async fn grouping_inputs<'a, W: Work + Send>(
        &mut self,
        block: &'a QueryBlockPlan,
        source: &RowSchema,
        input: &RowSchema,
        outer: Option<&RowSchema>,
        projected: &RowSchema,
        work: &mut W,
    ) -> Result<uqa_core::memory::Produced<Vec<&'a ScalarExpr>>, SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut grouping_inputs = uqa_core::memory::ProductionVec::new(control);
        let mut input_work = ReferenceWork {
            control: &control,
            work,
        };
        for set in std::iter::once(&block.group_by)
            .filter(|group| !group.is_empty())
            .chain(&block.grouping_sets)
        {
            input_work.checkpoint().await?;
            for expression in set {
                input_work.checkpoint().await?;
                let site_output = self.scope.variable_sites.as_mut().and_then(|sites| {
                    let site = sites.site(expression)?;
                    let name = sites.bare_name(site)?;
                    if source.has_unqualified_column(name) || source.column_is_ambiguous(name) {
                        return None;
                    }
                    let slot = projected.column_slot(name)?;
                    sites.resolutions.as_mut_slice()[site] =
                        super::super::VariableSiteResolution::Output;
                    block
                        .projections
                        .get(slot)
                        .map(|projection| &projection.expr)
                });
                let expression = site_output.unwrap_or(expression);
                let expression =
                crate::semantics::grouping_sets::resolve_grouping_expression_reference_with_control(
                    self.routines,
                    expression,
                    &block.projections,
                    input,
                    outer,
                    &self.parameters.values()?,
                    &control,
                )?;
                grouping_inputs.push_copy(expression)?;
                let mut value = self.in_placement(SetPlacement::GroupBy, |analysis| {
                    analysis.expression(expression, input, &block.subqueries)
                })?;
                self.parameters
                    .coerce_unknown(&mut value, &ColumnType::Text)?;
                if let Some(ty) = &value.ty {
                    crate::type_resolution::ComparisonSupport::Equality
                        .require_in_catalog(ty, self.routines)?;
                }
                self.query_key(expression, value.derivation, block, input)?;
            }
        }
        Ok(grouping_inputs.finish()?)
    }

    fn query_windows(&mut self, block: &QueryBlockPlan, input: &RowSchema) -> Result<(), SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut order_types = AnalysisVec::new(&control);
        order_types.reserve(block.windows.len(), &control)?;
        for (slot, window) in block.windows.iter().enumerate() {
            let inherited = window
                .inherited
                .map(|parent| {
                    order_types
                        .get(parent)
                        .filter(|_| parent < slot)
                        .ok_or_else(|| {
                            SQLError::Internal(
                                "window inheritance is outside its query block".into(),
                            )
                        })
                })
                .transpose()?;
            let order =
                self.window_definition(&window.spec, input, &block.subqueries, inherited)?;
            order_types.push(order, &control)?;
        }
        let mut result = Ok(());
        for expression in block
            .projections
            .iter()
            .map(|projection| &projection.expr)
            .chain(block.order_by.iter().map(|order| &order.expr))
        {
            expression.visit(&mut |node| {
                if result.is_ok() {
                    if let ScalarExpr::WindowCall { spec, .. } = node {
                        if spec.definition.is_none() {
                            result = self.window_specification(spec, input, &block.subqueries);
                        } else if spec
                            .definition
                            .is_some_and(|slot| slot >= block.windows.len())
                        {
                            result = Err(SQLError::Internal(
                                "window call is outside its query block".into(),
                            ));
                        }
                    }
                }
            });
        }
        result
    }

    pub(super) async fn values_with_work(
        &mut self,
        rows: &[Vec<ScalarExpr>],
        subqueries: &[QueryPlan],
        outer: Option<&RowSchema>,
        work: &mut (impl crate::catalog::work::Work + Send),
    ) -> Result<QueryOutput, SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut input_work = ReferenceWork {
            control: &control,
            work,
        };
        let mut columns = AnalysisVec::new(&control);
        let empty;
        let input = if let Some(row) = outer {
            row
        } else {
            empty = RowSchema::empty_with_control(&control)?;
            &empty
        };
        for (row_number, row) in rows.iter().enumerate() {
            input_work.checkpoint().await?;
            let mut position = 0;
            let mut push = |value: ExpressionType| -> Result<(), SQLError> {
                if row_number == 0 {
                    columns.push(AnalysisVec::new(&control), &control)?;
                }
                if let Some(column) = columns.get_mut(position) {
                    if !column.last().is_some_and(|previous: &ExpressionType| {
                        previous.same_resolved_values_input(&value)
                    }) {
                        column.push(value, &control)?;
                    }
                }
                position += 1;
                Ok(())
            };
            for expression in row {
                input_work.checkpoint().await?;
                let previous = self.enter_placement(SetPlacement::Values);
                let result = async {
                    if let Some(fields) = self
                        .expand_list_item(expression, input, subqueries, input_work.work)
                        .await?
                    {
                        for (_, field, _) in fields {
                            push(field)?;
                        }
                    } else {
                        push(
                            self.expression_with_work(
                                expression,
                                input,
                                subqueries,
                                input_work.work,
                            )
                            .await?,
                        )?;
                    }
                    Ok::<_, SQLError>(())
                }
                .await;
                self.restore_placement(previous);
                result?;
            }
            if position != columns.len() {
                return Err(error(
                    "42601",
                    "VALUES lists must all be the same length".into(),
                ));
            }
        }
        let width = columns.len();
        let mut output = QueryOutput::new(&control);
        output.types.reserve(width, &control)?;
        output.columns.reserve(width, &control)?;
        for (index, column) in columns.iter_mut().enumerate() {
            input_work.checkpoint().await?;
            let ty = self
                .common_with_work(
                    crate::type_resolution::CommonTypeContext::Values,
                    column,
                    input_work.work,
                )
                .await?;
            let mut value = ExpressionType::combined_owned(ty, column);
            // Resolve each column after all row expressions, retaining the relation's implicit output selection.
            let oid = value
                .derivation
                .common_oid(true, self.routines.enum_labels())?;
            value.derivation = crate::catalog::collations::derivation::Derivation::implicit(oid);
            value.record_fields = super::super::record_fields::common_fields(
                column.iter().map(|item| item.record_fields.as_ref()),
            );
            output.types.push(value, &control)?;
            output.columns.push(
                control.format(format_args!("column{}", index + 1))?,
                &control,
            )?;
        }
        Ok(output)
    }

    pub(super) fn alias_expression(
        &mut self,
        expression: &ScalarExpr,
        output: &QueryOutput,
        primary: &RowSchema,
        fallback: &RowSchema,
        subqueries: &[QueryPlan],
        clause: &str,
    ) -> Result<ExpressionType, SQLError> {
        inline(self.alias_expression_with_work(
            expression,
            output,
            (primary, fallback),
            subqueries,
            clause,
            &mut (),
        ))
    }

    async fn alias_expression_with_work<W: Work + Send>(
        &mut self,
        expression: &ScalarExpr,
        output: &QueryOutput,
        schemas: (&RowSchema, &RowSchema),
        subqueries: &[QueryPlan],
        clause: &str,
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        let (primary, fallback) = schemas;
        let site_output = self.scope.variable_sites.as_mut().and_then(|sites| {
            let site = sites.site(expression)?;
            let name = sites.bare_name(site)?;
            let slot = primary.column_slot(name)?;
            sites.resolutions.as_mut_slice()[site] = super::super::VariableSiteResolution::Output;
            Some(slot)
        });
        let index = site_output.or(match expression {
            ScalarExpr::Literal(uqa_core::Value::Int(position)) => Some(
                crate::semantics::query_output_position(*position, primary.len(), clause)?,
            ),
            ScalarExpr::Column(name) if primary.column_is_ambiguous(name) => {
                return Err(SQLError::Routine {
                    sqlstate: "42702".into(),
                    message: format!("{clause} \"{name}\" is ambiguous"),
                });
            }
            ScalarExpr::Column(name) => primary.column_slot(name),
            ScalarExpr::Position(position) if *position < output.types.len() => Some(*position),
            _ => None,
        });
        if let Some(index) = index.filter(|index| *index < output.types.len()) {
            if let Some(origin) = output.key_origin(index) {
                self.parameters.collations.require_key_at(origin);
            }
            let mut value = ExpressionType::resolved_owned(output.types[index].ty.clone());
            value.derivation = output.types[index].derivation;
            return Ok(value);
        }
        let mut value = if matches!(expression, ScalarExpr::Column(_) | ScalarExpr::Position(_)) {
            let input =
                overlay_outer_schema_with_control(primary, Some(fallback), &self.scope.control())?;
            self.expression_with_work(expression, &input, subqueries, work)
                .await?
        } else {
            self.expression_with_work(expression, fallback, subqueries, work)
                .await?
        };
        self.parameters
            .coerce_unknown(&mut value, &ColumnType::Text)?;
        Ok(value)
    }

    fn query_key(
        &mut self,
        expression: &ScalarExpr,
        selected: crate::catalog::collations::derivation::Derivation,
        block: &QueryBlockPlan,
        input: &RowSchema,
    ) -> Result<(), SQLError> {
        use crate::catalog::collations::derivation::Derivation;
        if !matches!(selected, Derivation::Conflict(..)) {
            return Ok(());
        }
        self.parameters
            .collations
            .require_key(expression, selected)?;
        let mut identity = None;
        for projection in &block.projections {
            if !self
                .parameters
                .collations
                .indeterminate_target(&projection.expr)
            {
                continue;
            }
            let same = if projection.expr == *expression {
                true
            } else {
                let parameters = self.parameters.values()?;
                let key = match &identity {
                    Some(key) => key,
                    None => identity.insert(crate::semantics::grouping_sets::expression_identity(
                        self.routines,
                        expression,
                        input,
                        &parameters,
                    )?),
                };
                *key == crate::semantics::grouping_sets::expression_identity(
                    self.routines,
                    &projection.expr,
                    input,
                    &parameters,
                )?
            };
            if same {
                self.parameters
                    .collations
                    .require_key(&projection.expr, selected)?;
                break;
            }
        }
        Ok(())
    }

    fn slice(
        &mut self,
        limit: Option<&ScalarExpr>,
        offset: Option<&ScalarExpr>,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<(), SQLError> {
        for (expression, context, placement) in offset
            .map(|value| (value, "OFFSET", SetPlacement::Offset))
            .into_iter()
            .chain(limit.map(|value| (value, "LIMIT", SetPlacement::Limit)))
        {
            let mut value = self.in_placement(placement, |analysis| {
                analysis.expression(expression, input, subqueries)
            })?;
            self.parameters
                .coerce_unknown(&mut value, &ColumnType::BigInteger)?;
            let ty = value.ty.as_deref().expect("coerced slice expression");
            if !crate::assignment_type_compatible(ty, &ColumnType::BigInteger) {
                return Err(error(
                    "42804",
                    format!(
                        "argument of {context} must be type bigint, not type {}",
                        ty.regtype_name()
                    ),
                ));
            }
            if analysis::references_local_column(expression, input) {
                return Err(error(
                    "42P10",
                    format!("argument of {context} must not contain variables"),
                ));
            }
        }
        Ok(())
    }
}
