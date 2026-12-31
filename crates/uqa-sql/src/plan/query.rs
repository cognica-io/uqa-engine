//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SELECT, source, projection, order, CTE, and mutation-child lowering.

use super::query_visit::PlanMut;
use super::scalar::lower_scalar_expression;
use super::{
    AccessPathPlan, AggregateClassifier, AssignmentPlan, CTECyclePlan, CTEPlan, CTESearchPlan,
    ComputePlan, Expr, ExpressionPlan, FromClause, JoinExecutionStrategy, MergeWhenPlan,
    NoRegisteredAggregates, OrderBy, OrderPlan, Projection, ProjectionPlan, QueryBlockPlan,
    QueryPlan, RelationalPlan, ScalarExpr, SelectStmt, SourcePlan, TableFunctionPlan, CTE,
};

mod computation;
mod expressions;
pub(in crate::plan) use expressions::ExpressionOrder;

mod catalog_views;

impl QueryBlockPlan {
    /// A target list with no grouping, sort, row locking, deferred substitutions or pagination.
    /// Its source and filter still determine which rows reach the target list.
    pub fn is_plain_projection(&self) -> bool {
        self.limit.is_none() && self.offset.is_none() && self.is_unordered_projection()
    }

    /// An unordered LIMIT can consume an index interval as its endpoint becomes
    /// available. A grouping, sort or row lock must keep its own access rules.
    pub fn limited_range_column(&self) -> Option<&ScalarExpr> {
        if self.limit.is_none()
            || self.with_ties
            || !self.subqueries.is_empty()
            || !matches!(self.access, AccessPathPlan::OperatorTree { .. })
            || !self.is_unordered_projection()
        {
            return None;
        }
        crate::retrieval::parameterized_range_column(self.r#where.as_ref()?)
    }

    /// An equality between one range attribute and a constant makes that
    /// attribute redundant for ordering. Resolve output aliases and ordinals
    /// before asking this question. A computed or collated key has its own
    /// ordering and cannot inherit the restriction on the underlying column.
    pub fn order_key_is_fixed(&self, key: &ScalarExpr) -> bool {
        use crate::catalog::collations::expression::scalar_clause;
        use crate::schema::SchemaExpression;
        use crate::semantics::mutation_inputs::top_level_column;
        let operand =
            |value: &ScalarExpr| value.is_literal() || matches!(value, ScalarExpr::Param(_));
        let key = key.uncollated();
        let Ok(clause) = scalar_clause(key) else {
            return false;
        };
        let key = clause
            .as_ref()
            .map_or(key, |collate| collate.argument.uncollated());
        if operand(key) {
            return true;
        }
        let Some(
            source @ SourcePlan::Table {
                executable_query: None,
                ..
            },
        ) = &self.from
        else {
            return false;
        };
        let Some(ScalarExpr::Binary { op, lhs, rhs }) = &self.r#where else {
            return false;
        };
        if !self.projects_input() || op.uncollated() != crate::ast::BinaryOp::Equal {
            return false;
        }
        let local = |expr: &ScalarExpr| match expr {
            ScalarExpr::QualifiedColumn { qualifier, .. } => {
                Some(qualifier.as_str()) == source.visible_qualifier()
            }
            _ => true,
        };
        let Some(field) = top_level_column(key).filter(|_| local(key)) else {
            return false;
        };
        let cmp = op
            .input_collation()
            .map(crate::catalog::collations::CollationSelection::oid);
        if clause.as_ref().and_then(|clause| clause.oid) != cmp {
            return false;
        }
        [(lhs, rhs), (rhs, lhs)].into_iter().any(|(column, value)| {
            if !operand(value.uncollated()) {
                return false;
            }
            let column = column.uncollated();
            let Ok(bound) = scalar_clause(column) else {
                return false;
            };
            if bound.as_ref().and_then(|collate| collate.oid) != cmp {
                return false;
            }
            let column = bound
                .as_ref()
                .map_or(column, |collate| collate.argument.uncollated());
            local(column) && top_level_column(column) == Some(field)
        })
    }

    /// A scalar projection can produce its row without scanning a table.
    pub fn is_result_projection(&self) -> bool {
        self.is_plain_projection()
            && self
                .from
                .as_ref()
                .is_none_or(|source| source.result_input().is_some())
    }

    fn is_unordered_projection(&self) -> bool {
        self.deferred_outer_rewrites.is_empty()
            && self.projects_input()
            && self.order_by.is_empty()
            && self.locking.is_empty()
    }

    /// Whether each target is projected from an input row without grouping,
    /// window computation or duplicate elimination.
    pub fn projects_input(&self) -> bool {
        matches!(self.compute, ComputePlan::Project)
            && self.group_by.is_empty()
            && self.grouping_sets.is_empty()
            && self.having.is_none()
            && self.windows.is_empty()
            && !self.distinct
            && self.distinct_on.is_empty()
    }

    /// A single reduction directly above the scan, before slicing.
    pub fn reduces_scan(&self) -> bool {
        matches!(
            (&self.compute, self.distinct),
            (ComputePlan::Project, true) | (ComputePlan::Aggregate, false)
        ) && self.distinct_on.is_empty()
            && self.having.is_none()
            && self.group_by.is_empty()
            && self.grouping_sets.is_empty()
            && self.windows.is_empty()
            && self.order_by.is_empty()
            && self.subqueries.is_empty()
    }

    /// A single DISTINCT output can consume equal values in adjacent runs
    /// when the physical input proves the order of that expression.
    pub fn distinct_scan_key(&self) -> Option<&ScalarExpr> {
        let [key] = self.projections.as_slice() else {
            return None;
        };
        (self.distinct && self.reduces_scan()).then_some(&key.expr)
    }

    fn scalar_projection(&self) -> Option<&ScalarExpr> {
        let [projection] = self.projections.as_slice() else {
            return None;
        };
        (self.from.is_none() && self.r#where.is_none() && self.is_plain_projection())
            .then_some(&projection.expr)
    }

    /// One scalar SELECT with no relational clauses or subplans. The caller must also reject set-returning routines using its selected catalog.
    pub fn is_single_expression(&self) -> bool {
        let Some(expression) = self.scalar_projection() else {
            return false;
        };
        if !self.subqueries.is_empty() {
            return false;
        }
        let mut window = false;
        expression.visit(&mut |node| window |= matches!(node, ScalarExpr::WindowCall { .. }));
        !window
    }
}

impl SourcePlan {
    /// A folded query or view retains the producer and its column aliases
    /// for resolving outer references, even when it produces just a Result.
    pub fn result_input(&self) -> Option<(&QueryBlockPlan, &[String])> {
        let (Self::Table {
            executable_query: Some(query),
            column_aliases,
            ..
        }
        | Self::Subquery {
            body: query,
            column_aliases,
            ..
        }) = self
        else {
            return None;
        };
        let RelationalPlan::QueryBlock(inner) = &query.root else {
            return None;
        };
        (query.ctes.is_empty() && inner.from.is_none() && inner.is_plain_projection())
            .then_some((inner, column_aliases))
    }

    /// A range item whose columns were fixed at definition time keeps its catalog identity after a rewrite into another query.
    pub(crate) fn relation_lookup_mode(
        &self,
        inherited: crate::catalog::resolution::RelationLookupMode,
    ) -> crate::catalog::resolution::RelationLookupMode {
        if matches!(
            self,
            Self::Table {
                bound_columns: Some(_),
                ..
            }
        ) {
            crate::catalog::resolution::RelationLookupMode::Bound
        } else {
            inherited
        }
    }
}

impl QueryPlan {
    pub fn relation_lookup_mode(&self) -> crate::catalog::resolution::RelationLookupMode {
        crate::catalog::resolution::RelationLookupMode::from_bound(self.relations_bound)
    }

    /// One unfiltered projection may forward the child's scalar value. Other consumers still need the wrapper row, including on empty input.
    pub fn forwarded_scalar_input(&self) -> Option<&Self> {
        if !self.ctes.is_empty() || self.relation_privilege_subject.is_some() {
            return None;
        }
        let RelationalPlan::QueryBlock(block) = &self.root else {
            return None;
        };
        if !block.privilege_columns.is_empty()
            || !block.privilege_subqueries.is_empty()
            || block.subqueries.len() != 1
        {
            return None;
        }
        let ScalarExpr::ScalarSubquery(slot) = block.scalar_projection()? else {
            return None;
        };
        let child = block.subqueries.get(*slot)?;
        (self.relation_lookup_mode() == child.relation_lookup_mode()).then_some(child)
    }

    /// Resolve successive scalar projections without retaining their parent executions.
    pub fn scalar_result_query(
        &self,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<&Self, crate::SQLError> {
        let mut current = self;
        while let Some(child) = current.forwarded_scalar_input() {
            control.check()?;
            current = child;
        }
        Ok(current)
    }

    /// Rewrite every physical scalar node owned by this query exactly once,
    /// including CTEs, relational sources, and scalar-subquery plans.
    pub fn rewrite_scalar_expressions(&mut self, rewrite: &mut dyn FnMut(&mut ScalarExpr)) {
        PlanMut::Query(self).rewrite(rewrite);
    }

    /// Visit every `FROM` item this query owns, including those of nested queries.
    pub fn visit_sources_mut(&mut self, visit: &mut dyn FnMut(&mut SourcePlan)) {
        PlanMut::Query(self).sources(visit);
    }

    #[must_use]
    pub fn lower(statement: SelectStmt) -> Self {
        Self::lower_with(statement, &NoRegisteredAggregates)
    }

    #[must_use]
    pub fn lower_with(mut statement: SelectStmt, aggregates: &dyn AggregateClassifier) -> Self {
        let ctes = lower_ctes(&statement.with, aggregates);
        statement.with.clear();
        let root = lower_relational_root(statement, aggregates);
        let mut plan = Self {
            analyzed_output: None,
            analyzed_source: None,
            analyzed_grouping: None,
            relation_privilege_subject: None,
            relations_bound: false,
            ctes,
            root,
        };
        plan.normalize_window_definitions()
            .expect("compiler windows belong to their query block");
        plan
    }
}

pub(super) fn lower_ctes(ctes: &[CTE], aggregates: &dyn AggregateClassifier) -> Vec<CTEPlan> {
    ctes.iter()
        .map(|cte| CTEPlan {
            name: cte.name.clone(),
            columns: cte.columns.clone(),
            recursive: cte.recursive,
            materialization: cte.materialization,
            search: cte.search.as_ref().map(|search| CTESearchPlan {
                columns: search.columns.clone(),
                breadth_first: search.breadth_first,
                sequence_column: search.sequence_column.clone(),
            }),
            cycle: cte.cycle.as_ref().map(|cycle| CTECyclePlan {
                columns: cycle.columns.clone(),
                mark_column: cycle.mark_column.clone(),
                mark_value: lower_scalar_expression(
                    cycle.mark_value.clone(),
                    aggregates,
                    &mut Vec::new(),
                ),
                mark_default: lower_scalar_expression(
                    cycle.mark_default.clone(),
                    aggregates,
                    &mut Vec::new(),
                ),
                path_column: cycle.path_column.clone(),
            }),
            body: super::CTEPlanBody::from(super::UnifiedPlan::lower_with(
                cte.body.clone().into_statement(),
                aggregates,
            )),
        })
        .collect()
}

pub(super) fn lower_assignments(
    assignments: Vec<(crate::ast::AssignmentTargets, Expr)>,
    aggregates: &dyn AggregateClassifier,
    subqueries: &mut Vec<QueryPlan>,
) -> Vec<AssignmentPlan> {
    assignments
        .into_iter()
        .map(|(target, expression)| AssignmentPlan {
            target: target
                .map(|expression| lower_scalar_expression(expression, aggregates, subqueries)),
            value: lower_scalar_expression(expression, aggregates, subqueries),
        })
        .collect()
}

pub(super) fn lower_targets(
    targets: Vec<crate::ast::AssignmentTarget>,
    aggregates: &dyn AggregateClassifier,
    subqueries: &mut Vec<QueryPlan>,
) -> Vec<crate::ast::AssignmentTarget<ScalarExpr>> {
    targets
        .into_iter()
        .map(|target| {
            target.map(|expression| lower_scalar_expression(expression, aggregates, subqueries))
        })
        .collect()
}

pub(super) fn lower_merge_when(
    clause: crate::ast::MergeWhen,
    aggregates: &dyn AggregateClassifier,
    subqueries: &mut Vec<QueryPlan>,
) -> MergeWhenPlan {
    let mut lower_optional = |expression: Option<Expr>| {
        expression.map(|expression| lower_scalar_expression(expression, aggregates, subqueries))
    };
    match clause {
        crate::ast::MergeWhen::UpdateMatched {
            condition,
            assignments,
        } => {
            let condition = lower_optional(condition);
            let assignments = lower_assignments(assignments, aggregates, subqueries);
            MergeWhenPlan::UpdateMatched {
                condition,
                assignments,
            }
        }
        crate::ast::MergeWhen::DeleteMatched { condition } => MergeWhenPlan::DeleteMatched {
            condition: lower_optional(condition),
        },
        crate::ast::MergeWhen::UpdateNotMatchedBySource {
            condition,
            assignments,
        } => {
            let condition = lower_optional(condition);
            let assignments = lower_assignments(assignments, aggregates, subqueries);
            MergeWhenPlan::UpdateNotMatchedBySource {
                condition,
                assignments,
            }
        }
        crate::ast::MergeWhen::DeleteNotMatchedBySource { condition } => {
            MergeWhenPlan::DeleteNotMatchedBySource {
                condition: lower_optional(condition),
            }
        }
        crate::ast::MergeWhen::InsertNotMatched {
            condition,
            columns,
            overriding,
            values,
        } => {
            let condition = lower_optional(condition);
            let values = values
                .into_iter()
                .map(|value| lower_scalar_expression(value, aggregates, subqueries))
                .collect();
            MergeWhenPlan::InsertNotMatched {
                condition,
                columns: lower_targets(columns, aggregates, subqueries),
                overriding,
                values,
            }
        }
        crate::ast::MergeWhen::NothingMatched { condition } => MergeWhenPlan::NothingMatched {
            condition: lower_optional(condition),
        },
        crate::ast::MergeWhen::NothingNotMatched { condition } => {
            MergeWhenPlan::NothingNotMatched {
                condition: lower_optional(condition),
            }
        }
        crate::ast::MergeWhen::NothingNotMatchedBySource { condition } => {
            MergeWhenPlan::NothingNotMatchedBySource {
                condition: lower_optional(condition),
            }
        }
    }
}
pub(super) fn lower_relational_root(
    mut statement: SelectStmt,
    aggregates: &dyn AggregateClassifier,
) -> RelationalPlan {
    if statement.set_op.is_none() && !statement.values.is_empty() {
        let mut subqueries = Vec::new();
        let rows = statement
            .values
            .into_iter()
            .map(|row| {
                row.into_iter()
                    .map(|expr| lower_scalar_expression(expr, aggregates, &mut subqueries))
                    .collect()
            })
            .collect();
        return RelationalPlan::Values { rows, subqueries };
    }
    let Some(set_op) = statement.set_op.take() else {
        return RelationalPlan::QueryBlock(Box::new(QueryBlockPlan::lower_with(
            statement, aggregates,
        )));
    };

    let left = if let Some(left) = set_op.left {
        QueryPlan::lower_with(*left, aggregates)
    } else {
        QueryPlan {
            analyzed_output: None,
            analyzed_source: None,
            analyzed_grouping: None,
            relation_privilege_subject: None,
            relations_bound: false,
            ctes: Vec::new(),
            root: RelationalPlan::QueryBlock(Box::new(QueryBlockPlan::lower_with(
                statement, aggregates,
            ))),
        }
    };
    let right = QueryPlan::lower_with(set_op.right, aggregates);
    let mut subqueries = Vec::new();
    RelationalPlan::SetOp {
        kind: set_op.kind,
        all: set_op.all,
        left: Box::new(left),
        right: Box::new(right),
        order_by: set_op
            .combined_order_by
            .into_iter()
            .map(|order| OrderPlan::lower_with(order, aggregates, &mut subqueries))
            .collect(),
        limit: set_op
            .combined_limit
            .map(|expr| Box::new(lower_scalar_expression(expr, aggregates, &mut subqueries))),
        with_ties: set_op.combined_with_ties,
        offset: set_op
            .combined_offset
            .map(|expr| Box::new(lower_scalar_expression(expr, aggregates, &mut subqueries))),
        subqueries,
    }
}

impl QueryBlockPlan {
    fn lower_with(statement: SelectStmt, aggregates: &dyn AggregateClassifier) -> Self {
        debug_assert_eq!(statement.with.len(), 0);
        debug_assert!(statement.set_op.is_none());
        let mut subqueries = Vec::new();
        let projections: Vec<ProjectionPlan> = statement
            .projections
            .into_iter()
            .map(|projection| ProjectionPlan::lower_with(projection, aggregates, &mut subqueries))
            .collect();
        let windows: Vec<_> = statement
            .windows
            .into_iter()
            .map(|definition| crate::ast::WindowDefinition {
                name: definition.name,
                inherited: definition.inherited,
                spec: super::scalar::lower_window_spec(
                    definition.spec,
                    aggregates,
                    &mut subqueries,
                ),
            })
            .collect();
        let mut block = Self {
            deferred_outer_rewrites: Vec::new(),
            windows,
            projections,
            privilege_columns: uqa_core::memory::OwnedSet::new(),
            privilege_subqueries: Vec::new(),
            grouping_targets: Vec::new(),
            from: statement
                .from
                .map(|source| SourcePlan::lower_with(source, aggregates, &mut subqueries)),
            r#where: statement
                .r#where
                .map(|expr| lower_scalar_expression(expr, aggregates, &mut subqueries)),
            compute: ComputePlan::Project,
            group_by: statement
                .group_by
                .into_iter()
                .map(|expr| lower_scalar_expression(expr, aggregates, &mut subqueries))
                .collect(),
            grouping_sets: statement
                .grouping_sets
                .into_iter()
                .map(|set| {
                    set.into_iter()
                        .map(|expr| lower_scalar_expression(expr, aggregates, &mut subqueries))
                        .collect()
                })
                .collect(),
            group_distinct: statement.group_distinct,
            having: statement
                .having
                .map(|expr| lower_scalar_expression(expr, aggregates, &mut subqueries)),
            order_by: statement
                .order_by
                .into_iter()
                .map(|order| OrderPlan::lower_with(order, aggregates, &mut subqueries))
                .collect(),
            limit: statement
                .limit
                .map(|expr| lower_scalar_expression(expr, aggregates, &mut subqueries)),
            with_ties: statement.with_ties,
            offset: statement
                .offset
                .map(|expr| lower_scalar_expression(expr, aggregates, &mut subqueries)),
            distinct: statement.distinct,
            distinct_on: statement
                .distinct_on
                .into_iter()
                .map(|expr| lower_scalar_expression(expr, aggregates, &mut subqueries))
                .collect(),
            subqueries,
            access: AccessPathPlan::Row,
            locking: statement.locking,
        };
        block.compute = block.compute_kind(aggregates);
        block
    }

    /// Expression nodes evaluated while executing this query block. Query
    /// bodies under `FROM (SELECT ...)` are excluded because their child plan
    /// installs its own expression scope when it executes.
    #[must_use]
    pub fn expressions(&self) -> Vec<&ScalarExpr> {
        let mut expressions = Vec::new();
        self.visit_expressions(&mut |expression| expressions.push(expression));
        expressions
    }

    /// Borrow direct source roots followed by this query's own roots. Derived-query bodies and scalar-query arenas keep their separate namespaces.
    pub fn visit_expressions<'a>(&'a self, visit: &mut dyn FnMut(&'a ScalarExpr)) {
        self.try_visit_expressions(&mut |expression| {
            visit(expression);
            Ok::<_, std::convert::Infallible>(true)
        })
        .unwrap_or_else(|never| match never {});
    }

    /// Visit direct expression roots in initialization order. Return false when the callback stops successfully; an error also stops before the next root.
    pub fn try_visit_expressions<'a, E>(
        &'a self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<bool, E>,
    ) -> Result<bool, E> {
        if let Some(source) = &self.from {
            if !source.try_visit_expressions(visit)? {
                return Ok(false);
            }
        }
        for expression in self.query_expressions() {
            if !visit(expression)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Expressions initialized when opening a scan whose target list is bound on its first read.
    pub fn scan_input_expressions(&self) -> impl Iterator<Item = &ScalarExpr> {
        self.expression_steps(ExpressionOrder::ScanInputs).flatten()
    }

    /// Expressions at this query level, excluding FROM-item inputs and join conditions, which have their own namespaces.
    pub fn query_expressions(&self) -> impl Iterator<Item = &ScalarExpr> {
        self.expression_steps(ExpressionOrder::Initialization)
            .flatten()
    }
}

impl SourcePlan {
    /// SQL-visible relation qualifier for a non-join FROM item. `PostgreSQL` uses the local function name, not its schema-qualified lookup identity, when a table function has no explicit alias.
    #[must_use]
    pub fn visible_qualifier(&self) -> Option<&str> {
        match self {
            crate::plan::SourcePlan::RetainedRows(_) => None,
            Self::Table {
                qualifier, alias, ..
            } => Some(alias.as_deref().unwrap_or(qualifier)),
            Self::Function {
                output_name, alias, ..
            } => Some(alias.as_deref().unwrap_or(output_name)),
            Self::FunctionGroup {
                functions, alias, ..
            } => alias.as_deref().or_else(|| {
                functions
                    .first()
                    .map(|function| function.output_name.as_str())
            }),
            Self::Values {
                alias,
                internal_relation,
                ..
            } => internal_relation
                .is_none()
                .then_some(alias.as_deref())
                .flatten(),
            Self::Subquery { alias, .. } => alias.as_deref(),
            Self::Join { alias, .. } => alias.as_deref(),
        }
    }

    /// The range-table name for diagnostics and stored SQL. Anonymous ranges
    /// receive a display name without making that name visible to SQL binding.
    #[must_use]
    pub fn range_entry_name(&self) -> &str {
        self.visible_qualifier().unwrap_or_else(|| match self {
            Self::Join { .. } => crate::ast::JoinKind::range_name(None),
            Self::Values {
                alias: Some(alias), ..
            } => alias,
            _ => "unnamed_subquery",
        })
    }

    /// Return the range visible under this qualifier at the current query level. A join alias hides the namespaces of its inputs.
    pub fn visible_source(&self, qualifier: &str) -> Option<&Self> {
        match self {
            Self::Join {
                left,
                right,
                alias: None,
                ..
            } => left
                .visible_source(qualifier)
                .or_else(|| right.visible_source(qualifier)),
            _ => (self.visible_qualifier() == Some(qualifier)).then_some(self),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "plan lowering preserves exhaustive variants and structural identities"
    )]
    pub(super) fn lower_with(
        source: FromClause,
        aggregates: &dyn AggregateClassifier,
        subqueries: &mut Vec<QueryPlan>,
    ) -> Self {
        match source {
            FromClause::RetainedRows(source) => Self::RetainedRows(source),
            FromClause::Table {
                name,
                qualifier,
                alias,
                column_aliases,
                bound_columns,
                include_descendants,
            } => Self::Table {
                scan_column_aliases: Vec::new(),
                executable_query: None,
                name,
                qualifier,
                alias,
                column_aliases,
                bound_columns,
                include_descendants,
            },
            FromClause::Join {
                comma,
                left,
                right,
                kind,
                on,
                using,
                natural,
                alias,
                column_aliases,
                lateral,
            } => Self::Join {
                comma,
                left: Box::new(Self::lower_with(*left, aggregates, subqueries)),
                right: Box::new(Self::lower_with(*right, aggregates, subqueries)),
                kind,
                on: on.map(|expr| lower_scalar_expression(expr, aggregates, subqueries)),
                using,
                natural,
                alias,
                column_aliases,
                lateral,
                strategy: JoinExecutionStrategy::Auto,
            },
            FromClause::Values {
                lateral,
                rows,
                alias,
                column_aliases,
                internal_relation,
                internal_column_types,
                internal_column_collations,
            } => Self::Values {
                lateral,
                rows: rows
                    .into_iter()
                    .map(|row| {
                        row.into_iter()
                            .map(|expr| lower_scalar_expression(expr, aggregates, subqueries))
                            .collect()
                    })
                    .collect(),
                alias,
                column_aliases,
                internal_relation,
                internal_column_types,
                internal_column_collations,
            },
            FromClause::Function {
                name,
                binding,
                output_name,
                relations,
                args,
                alias,
                column_aliases,
                ordinality,
                column_types,
            } => Self::Function {
                name,
                binding,
                output_name,
                relations,
                args: args
                    .into_iter()
                    .map(|expr| lower_scalar_expression(expr, aggregates, subqueries))
                    .collect(),
                alias,
                column_aliases,
                ordinality,
                column_types,
            },
            FromClause::FunctionGroup {
                functions,
                alias,
                column_aliases,
                ordinality,
            } => Self::FunctionGroup {
                functions: functions
                    .into_iter()
                    .map(|function| TableFunctionPlan {
                        name: function.name,
                        binding: function.binding,
                        output_name: function.output_name,
                        relations: function.relations,
                        args: function
                            .args
                            .into_iter()
                            .map(|expr| lower_scalar_expression(expr, aggregates, subqueries))
                            .collect(),
                        column_aliases: function.column_aliases,
                        column_types: function.column_types,
                    })
                    .collect(),
                alias,
                column_aliases,
                ordinality,
            },
            FromClause::Subquery {
                lateral,
                body,
                alias,
                column_aliases,
            } => Self::Subquery {
                captured_output: None,
                lateral,
                body: Box::new(QueryPlan::lower_with(*body, aggregates)),
                alias,
                column_aliases,
            },
        }
    }

    /// Visit scalar roots in this source's expression namespace. Derived-query bodies retain their own scope. Return false on a successful callback stop; an error also stops before the next root.
    pub fn try_visit_expressions<'a, E>(
        &'a self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<bool, E>,
    ) -> Result<bool, E> {
        let (children, expressions) = self.expression_inputs();
        for child in children.into_iter().flatten() {
            if !child.try_visit_expressions(visit)? {
                return Ok(false);
            }
        }
        for expression in expressions.flatten() {
            if !visit(expression)? {
                return Ok(false);
            }
        }
        Ok(true)
    }

    /// Append scalar inputs owned by this source, including JOIN predicates; nested query bodies retain their own expression scope.
    pub fn push_expressions<'a>(&'a self, output: &mut Vec<&'a ScalarExpr>) {
        self.try_visit_expressions(&mut |expression| {
            output.push(expression);
            Ok::<_, std::convert::Infallible>(true)
        })
        .unwrap_or_else(|never| match never {});
    }

    pub fn collect_tables(&self, output: &mut Vec<(String, Option<String>)>) {
        match self {
            crate::plan::SourcePlan::RetainedRows(_) => {}
            Self::Table {
                name,
                qualifier,
                alias,
                ..
            } => output.push((
                name.clone(),
                Some(alias.as_ref().unwrap_or(qualifier).clone()),
            )),
            Self::Join { left, right, .. } => {
                left.collect_tables(output);
                right.collect_tables(output);
            }
            Self::Values { .. }
            | Self::Function { .. }
            | Self::FunctionGroup { .. }
            | Self::Subquery { .. } => {}
        }
    }
}

impl ProjectionPlan {
    pub(super) fn lower_with(
        projection: Projection,
        aggregates: &dyn AggregateClassifier,
        subqueries: &mut Vec<QueryPlan>,
    ) -> Self {
        Self {
            expr: lower_scalar_expression(projection.expr, aggregates, subqueries),
            alias: projection.alias,
        }
    }
}

impl OrderPlan {
    fn lower_with(
        order: OrderBy,
        aggregates: &dyn AggregateClassifier,
        subqueries: &mut Vec<QueryPlan>,
    ) -> Self {
        Self {
            expr: lower_scalar_expression(order.expr, aggregates, subqueries),
            descending: order.descending,
            nulls: order.nulls,
        }
    }
}

impl ExpressionPlan {
    /// Normalize predecessor range nodes while retaining bindings and assigning independent subquery slots to repeated operands.
    pub fn upgrade_legacy_range_predicates(&mut self) -> Result<bool, crate::SQLError> {
        crate::type_resolution::between::restore_expression(self)
    }

    #[must_use]
    pub fn lower(expression: Expr) -> Self {
        Self::lower_with(expression, &NoRegisteredAggregates)
    }

    pub fn lower_with(expression: Expr, aggregates: &dyn AggregateClassifier) -> Self {
        let mut subqueries = Vec::new();
        let scalar = lower_scalar_expression(expression, aggregates, &mut subqueries);
        Self { scalar, subqueries }
    }
}
