//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{CopyPurpose, Copying, Result};
use crate::plan::{
    CTECyclePlan, CTEPlan, CTEPlanBody, CTESearchPlan, OrderPlan, ProjectionPlan, QueryBlockPlan,
    QueryPlan, RelationalPlan,
};
use crate::{
    ast::WindowDefinition, ScalarExpr, ScalarFrameBound, ScalarWindowFrame, ScalarWindowSpec,
};
use uqa_core::memory::{Produced, ProductionControl};

mod children;
use children::{Children, Direct};

#[derive(Default)]
struct BlockOverrides<'a> {
    projections: Option<Produced<Vec<ProjectionPlan>>>,
    order_by: Option<Produced<Vec<OrderPlan>>>,
    group_keys: Option<&'a [ScalarExpr]>,
}

/// A borrowed block and the input clauses needed by its next owner. Grouping can inspect either view without allocating a replacement.
#[derive(Clone, Copy)]
pub struct QueryBlockInput<'a> {
    pub(crate) block: &'a QueryBlockPlan,
    pub(in crate::plan) include_source: bool,
}

impl<'a> QueryBlockInput<'a> {
    pub(crate) fn complete(block: &'a QueryBlockPlan) -> Self {
        Self {
            block,
            include_source: true,
        }
    }

    /// A physical operator has already consumed FROM and WHERE. Row locking retains them for qualification rechecks.
    pub fn after_filter(block: &'a QueryBlockPlan) -> Self {
        Self {
            block,
            include_source: !block.locking.is_empty(),
        }
    }

    pub(super) fn copy_block(self, copying: &mut Copying<'_>) -> Result<QueryBlockPlan> {
        self.copy_block_from(copying, &Direct)
    }

    fn copy_block_from<'c>(
        self,
        copying: &mut Copying<'c>,
        children: &impl Children<'a, 'c>,
    ) -> Result<QueryBlockPlan> {
        copying.field("block", |copying| {
            self.copy_fields(copying, BlockOverrides::default(), children)
        })
    }

    fn copy_fields<'c>(
        self,
        copying: &mut Copying<'c>,
        overrides: BlockOverrides<'_>,
        children: &impl Children<'a, 'c>,
    ) -> Result<QueryBlockPlan> {
        let consumed;
        let input = if self.include_source {
            self.block
        } else {
            consumed = crate::plan::mutable::construction::empty_projection_block();
            &consumed
        };
        copying.block_fields_using(self.block, input, self.block, overrides, children)
    }
}

impl QueryBlockPlan {
    /// Capture the clauses a physical operator needs above its already filtered input. A row-lock recheck can replay the input and its qualification. An expanded target list transfers its existing reservation.
    pub fn copy_computation_with_control(
        &self,
        projections: Option<Produced<Vec<ProjectionPlan>>>,
        order_by: Option<Produced<Vec<OrderPlan>>>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>> {
        control.check()?;
        let mut copying = Copying::new(*control);
        let block = QueryBlockInput::after_filter(self).copy_fields(
            &mut copying,
            BlockOverrides {
                projections,
                order_by,
                group_keys: None,
            },
            &Direct,
        )?;
        copying.finish(block)
    }

    /// Copy the active grouping keys directly into the independent query block for one grouping set.
    pub(crate) fn copy_grouping_set(&self, keys: &[ScalarExpr]) -> Result<Self> {
        let mut copying = Copying::new(ProductionControl::uncontrolled());
        copying.block_fields_using(
            self,
            self,
            self,
            BlockOverrides {
                group_keys: Some(keys),
                ..BlockOverrides::default()
            },
            &Direct,
        )
    }

    /// Build the aggregate evaluator's input from grouped expressions, HAVING and the scalar subquery arena. Sorting and row limits run above this operator.
    pub(crate) fn aggregate_evaluation_with_projections(
        &self,
        projections: Produced<Vec<ProjectionPlan>>,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<Self>> {
        control.check()?;
        let empty = crate::plan::mutable::construction::empty_projection_block();
        let mut copying = Copying::new(*control);
        let block = copying.block_fields_using(
            self,
            &empty,
            &empty,
            BlockOverrides {
                projections: Some(projections),
                ..BlockOverrides::default()
            },
            &Direct,
        )?;
        copying.finish(block)
    }
}

impl ProjectionPlan {
    /// Copy an executable target and its optional SQL label into the request allowance.
    pub fn clone_with_control(&self, control: &ProductionControl<'_>) -> Result<Produced<Self>> {
        let mut copying = Copying::new(*control);
        let projection = copying.projection(self)?;
        copying.finish(projection)
    }
}

impl<'c> Copying<'c> {
    pub(crate) fn query(&mut self, query: &QueryPlan) -> Result<QueryPlan> {
        if self.purpose == CopyPurpose::Stored {
            return super::stored_plan::project(query, self);
        }
        children::copy_query(self, query)
    }

    pub(in crate::plan) fn query_fields(&mut self, query: &QueryPlan) -> Result<QueryPlan> {
        self.query_fields_using(query, |copying| copying.relational(&query.root))
    }

    pub(super) fn query_fields_using(
        &mut self,
        query: &QueryPlan,
        root: impl FnOnce(&mut Self) -> Result<RelationalPlan>,
    ) -> Result<QueryPlan> {
        self.query_fields_with_ctes(query, &query.ctes, root)
    }

    pub(super) fn query_fields_with_ctes(
        &mut self,
        query: &QueryPlan,
        ctes: &[CTEPlan],
        root: impl FnOnce(&mut Self) -> Result<RelationalPlan>,
    ) -> Result<QueryPlan> {
        self.query_fields_from(query, ctes, &Direct, root)
    }

    fn query_fields_from<'q>(
        &mut self,
        query: &QueryPlan,
        ctes: &'q [CTEPlan],
        children: &impl Children<'q, 'c>,
        root: impl FnOnce(&mut Self) -> Result<RelationalPlan>,
    ) -> Result<QueryPlan> {
        self.check()?;
        Ok(QueryPlan {
            analyzed_output: if self.purpose == CopyPurpose::Stored {
                None
            } else {
                query.analyzed_output.clone()
            },
            analyzed_source: if self.purpose == CopyPurpose::Stored {
                None
            } else {
                query.analyzed_source.clone()
            },
            analyzed_grouping: self.field("analyzed_grouping", |copying| {
                if copying.purpose == CopyPurpose::Stored {
                    return Ok(None);
                }
                query
                    .analyzed_grouping
                    .as_ref()
                    .map(|grouping| grouping.copy_with(copying))
                    .transpose()
            })?,
            relations_bound: query.relations_bound,
            relation_privilege_subject: self.field("relation_privilege_subject", |copying| {
                if copying.purpose == CopyPurpose::Stored {
                    Ok(None)
                } else {
                    copying.role(query.relation_privilege_subject.as_ref())
                }
            })?,
            ctes: self.field("ctes", |copying| {
                copying.map(ctes.iter().enumerate(), |copying, (index, cte)| {
                    copying.cte_body_using(cte, |copying, query| {
                        children.query(copying, crate::plan::QueryChildSlot::CTE(index), query)
                    })
                })
            })?,
            root: self.field("root", root)?,
        })
    }

    pub(super) fn cte(&mut self, cte: &CTEPlan) -> Result<CTEPlan> {
        self.cte_body_using(cte, Self::query)
    }

    fn cte_body_using<'q>(
        &mut self,
        cte: &'q CTEPlan,
        child: impl FnOnce(&mut Self, &'q QueryPlan) -> Result<QueryPlan>,
    ) -> Result<CTEPlan> {
        self.cte_using(cte, |copying| {
            Ok(match &cte.body {
                CTEPlanBody::Query(query) => {
                    CTEPlanBody::Query(copying.boxed(|copying| child(copying, query))?)
                }
                CTEPlanBody::Command(command) => {
                    CTEPlanBody::Command(copying.boxed(|copying| {
                        copying.field("command", |copying| copying.command_syntax(command))
                    })?)
                }
            })
        })
    }

    pub(super) fn cte_using(
        &mut self,
        cte: &CTEPlan,
        body: impl FnOnce(&mut Self) -> Result<CTEPlanBody>,
    ) -> Result<CTEPlan> {
        self.check()?;
        Ok(CTEPlan {
            name: self.text(&cte.name)?,
            columns: self.texts(&cte.columns)?,
            recursive: cte.recursive,
            materialization: cte.materialization,
            search: cte
                .search
                .as_ref()
                .map(|search| {
                    Ok::<_, crate::SQLError>(CTESearchPlan {
                        columns: self.texts(&search.columns)?,
                        breadth_first: search.breadth_first,
                        sequence_column: self.text(&search.sequence_column)?,
                    })
                })
                .transpose()?,
            cycle: self.field("cycle", |copying| {
                cte.cycle
                    .as_ref()
                    .map(|cycle| {
                        Ok::<_, crate::SQLError>(CTECyclePlan {
                            columns: copying.texts(&cycle.columns)?,
                            mark_column: copying.text(&cycle.mark_column)?,
                            mark_value: copying
                                .field("mark_value", |copying| copying.scalar(&cycle.mark_value))?,
                            mark_default: copying.field("mark_default", |copying| {
                                copying.scalar(&cycle.mark_default)
                            })?,
                            path_column: copying.text(&cycle.path_column)?,
                        })
                    })
                    .transpose()
            })?,
            body: self.field("body", body)?,
        })
    }

    pub(super) fn relational(&mut self, root: &RelationalPlan) -> Result<RelationalPlan> {
        self.relational_from(root, &Direct)
    }

    fn relational_from<'q>(
        &mut self,
        root: &'q RelationalPlan,
        children: &impl Children<'q, 'c>,
    ) -> Result<RelationalPlan> {
        use crate::plan::QueryChildSlot;
        self.check()?;
        Ok(match root {
            RelationalPlan::QueryBlock(block) => {
                RelationalPlan::QueryBlock(self.boxed(|copying| {
                    QueryBlockInput::complete(block).copy_block_from(copying, children)
                })?)
            }
            RelationalPlan::Values { rows, subqueries } => RelationalPlan::Values {
                rows: self.field("rows", |copying| copying.rows(rows))?,
                subqueries: self
                    .field("subqueries", |copying| children.arena(copying, subqueries))?,
            },
            RelationalPlan::SetOp { left, right, .. } => self.set_operation_from(
                root,
                |copying| {
                    copying.boxed(|copying| children.query(copying, QueryChildSlot::Left, left))
                },
                |copying| {
                    copying.boxed(|copying| children.query(copying, QueryChildSlot::Right, right))
                },
                children,
            )?,
        })
    }

    pub(super) fn set_operation_using(
        &mut self,
        root: &RelationalPlan,
        left: impl FnOnce(&mut Self) -> Result<Box<QueryPlan>>,
        right: impl FnOnce(&mut Self) -> Result<Box<QueryPlan>>,
    ) -> Result<RelationalPlan> {
        self.set_operation_from(root, left, right, &Direct)
    }

    fn set_operation_from<'q>(
        &mut self,
        root: &'q RelationalPlan,
        left: impl FnOnce(&mut Self) -> Result<Box<QueryPlan>>,
        right: impl FnOnce(&mut Self) -> Result<Box<QueryPlan>>,
        children: &impl Children<'q, 'c>,
    ) -> Result<RelationalPlan> {
        let RelationalPlan::SetOp {
            kind,
            all,
            order_by,
            limit,
            with_ties,
            offset,
            subqueries,
            ..
        } = root
        else {
            return Err(crate::SQLError::Internal(
                "set construction requires a set operation".into(),
            ));
        };
        Ok(RelationalPlan::SetOp {
            kind: *kind,
            all: *all,
            left: self.field("left", left)?,
            right: self.field("right", right)?,
            order_by: self.field("order_by", |copying| {
                copying.map(order_by.iter(), Self::order)
            })?,
            limit: self.field("limit", |copying| {
                copying.optional_scalar_box(limit.as_deref())
            })?,
            with_ties: *with_ties,
            offset: self.field("offset", |copying| {
                copying.optional_scalar_box(offset.as_deref())
            })?,
            subqueries: self.field("subqueries", |copying| children.arena(copying, subqueries))?,
        })
    }

    pub(super) fn block(&mut self, block: &QueryBlockPlan) -> Result<QueryBlockPlan> {
        QueryBlockInput::complete(block).copy_block(self)
    }

    /// Keep a separate rewrite owner for each execution-only list. Stored
    /// query syntax has neither bound aliases nor outer-row substitutions.
    fn execution_list<T>(
        &mut self,
        name: &'static str,
        build: impl FnOnce(&mut Self) -> Result<Vec<T>>,
    ) -> Result<Vec<T>> {
        self.field(name, |copying| {
            if copying.purpose == CopyPurpose::Stored {
                Ok(Vec::new())
            } else {
                build(copying)
            }
        })
    }

    fn grouping_targets(
        &mut self,
        groups: &[Vec<Option<usize>>],
    ) -> Result<Vec<Vec<Option<usize>>>> {
        let mut sets = uqa_core::memory::ProductionVec::new(self.control);
        sets.reserve(groups.len())?;
        for references in groups {
            self.control.check()?;
            let mut targets = uqa_core::memory::ProductionVec::new(self.control);
            targets.extend_from_slice(references)?;
            sets.push_produced(targets.finish()?)?;
        }
        Ok(self.take(sets.finish()?))
    }

    fn block_fields_using<'q>(
        &mut self,
        block: &'q QueryBlockPlan,
        input: &QueryBlockPlan,
        output: &QueryBlockPlan,
        overrides: BlockOverrides<'_>,
        children: &impl Children<'q, 'c>,
    ) -> Result<QueryBlockPlan> {
        let BlockOverrides {
            projections,
            order_by,
            group_keys,
        } = overrides;
        let (group_by, grouping_sets) = match group_keys {
            Some(keys) => (keys, &[][..]),
            None => (block.group_by.as_slice(), block.grouping_sets.as_slice()),
        };
        let deferred_outer_rewrites =
            self.execution_list("deferred_outer_rewrites", |copying| {
                copying.map(input.deferred_outer_rewrites.iter(), |copying, rewrite| {
                    rewrite.copy_with(copying)
                })
            })?;
        let windows = self.field("windows", |copying| {
            copying.map(output.windows.iter(), Self::window_definition)
        })?;
        let projections = self.field("projections", |copying| match projections {
            Some(projections) => Ok(copying.take(projections)),
            None => copying.map(block.projections.iter(), Self::projection),
        })?;
        let (privilege_columns, privilege_subqueries) =
            self.field("projection_privileges", |copying| {
                let columns = copying.set(&input.privilege_columns, Self::identity)?;
                let mut slots = uqa_core::memory::ProductionVec::new(copying.control);
                slots.extend_from_slice(&input.privilege_subqueries)?;
                Ok((columns, copying.take(slots.finish()?)))
            })?;
        Ok(QueryBlockPlan {
            scan_column_aliases: self.execution_list("scan_column_aliases", |copying| {
                copying.texts(&input.scan_column_aliases)
            })?,
            deferred_outer_rewrites,
            windows,
            projections,
            privilege_columns,
            privilege_subqueries,
            from: self.field("from", |copying| {
                input
                    .from
                    .as_ref()
                    .map(|source| copying.source(source))
                    .transpose()
            })?,
            r#where: self.field("where", |copying| {
                copying.optional_scalar(input.r#where.as_ref())
            })?,
            compute: block.compute.clone(),
            group_by: self.field("group_by", |copying| {
                copying.map(group_by.iter(), Self::scalar)
            })?,
            grouping_sets: self.field("grouping_sets", |copying| copying.rows(grouping_sets))?,
            grouping_targets: self.field("grouping_targets", |copying| {
                let sets = if group_keys.is_none() {
                    block.grouping_targets.as_slice()
                } else {
                    &[]
                };
                copying.grouping_targets(sets)
            })?,
            group_distinct: block.group_distinct,
            having: self.field("having", |copying| {
                copying.optional_scalar(block.having.as_ref())
            })?,
            order_by: self.field("order_by", |copying| match order_by {
                Some(terms) => Ok(copying.take(terms)),
                None => copying.map(output.order_by.iter(), Self::order),
            })?,
            limit: self.field("limit", |copying| {
                copying.optional_scalar(output.limit.as_ref())
            })?,
            with_ties: output.with_ties,
            offset: self.field("offset", |copying| {
                copying.optional_scalar(output.offset.as_ref())
            })?,
            distinct: output.distinct,
            distinct_on: self.field("distinct_on", |copying| {
                copying.map(output.distinct_on.iter(), Self::scalar)
            })?,
            subqueries: self.field("subqueries", |copying| {
                children.arena(copying, &block.subqueries)
            })?,
            access: input.access.clone(),
            locking: self.field("locking", |copying| {
                copying.map(output.locking.iter(), |copying, clause| {
                    Ok(crate::ast::LockingClause {
                        problem: clause.problem,
                        strength: clause.strength,
                        wait: clause.wait,
                        relations: copying.texts(&clause.relations)?,
                    })
                })
            })?,
        })
    }

    pub(super) fn rows(
        &mut self,
        rows: &[Vec<crate::ScalarExpr>],
    ) -> Result<Vec<Vec<crate::ScalarExpr>>> {
        self.map(rows.iter(), |copying, row| {
            if copying.fields.is_none() {
                return copying.map(row.iter(), Self::scalar);
            }
            let control = copying.control;
            copying.scalar_values(
                row.iter()
                    .map(|expression| Ok(expression.copy_for_rewrite(&control)?)),
            )
        })
    }

    pub(super) fn projection(&mut self, projection: &ProjectionPlan) -> Result<ProjectionPlan> {
        Ok(ProjectionPlan {
            expr: self.scalar(&projection.expr)?,
            alias: self.field("alias", |copying| {
                copying.optional_text(projection.alias.as_deref())
            })?,
        })
    }

    pub(super) fn order(&mut self, order: &OrderPlan) -> Result<OrderPlan> {
        Ok(OrderPlan {
            expr: self.scalar(&order.expr)?,
            descending: order.descending,
            nulls: order.nulls,
        })
    }

    fn window_definition(
        &mut self,
        window: &WindowDefinition<ScalarWindowSpec>,
    ) -> Result<WindowDefinition<ScalarWindowSpec>> {
        Ok(WindowDefinition {
            name: self.optional_text(window.name.as_deref())?,
            inherited: window.inherited,
            spec: self.field("spec", |copying| copying.window(&window.spec))?,
        })
    }

    fn window(&mut self, window: &ScalarWindowSpec) -> Result<ScalarWindowSpec> {
        Ok(ScalarWindowSpec {
            definition: window.definition,
            partition_by: self.field("partition_by", |copying| {
                copying.map(window.partition_by.iter(), Self::scalar)
            })?,
            order_by: self.field("order_by", |copying| {
                copying.map(window.order_by.iter(), |copying, order| {
                    Ok(crate::ScalarOrder {
                        expr: copying.scalar(&order.expr)?,
                        descending: order.descending,
                        nulls: order.nulls,
                    })
                })
            })?,
            frame: self.field("frame", |copying| {
                window
                    .frame
                    .as_ref()
                    .map(|frame| {
                        Ok::<_, crate::SQLError>(ScalarWindowFrame {
                            mode: frame.mode,
                            start: copying.field("start", |copying| copying.bound(&frame.start))?,
                            end: copying.field("end", |copying| copying.bound(&frame.end))?,
                            between: frame.between,
                            exclusion: frame.exclusion,
                        })
                    })
                    .transpose()
            })?,
        })
    }

    fn bound(&mut self, bound: &ScalarFrameBound) -> Result<ScalarFrameBound> {
        Ok(match bound {
            ScalarFrameBound::UnboundedPreceding => ScalarFrameBound::UnboundedPreceding,
            ScalarFrameBound::UnboundedFollowing => ScalarFrameBound::UnboundedFollowing,
            ScalarFrameBound::CurrentRow => ScalarFrameBound::CurrentRow,
            ScalarFrameBound::Preceding(value) => {
                ScalarFrameBound::Preceding(self.scalar_box(value)?)
            }
            ScalarFrameBound::Following(value) => {
                ScalarFrameBound::Following(self.scalar_box(value)?)
            }
        })
    }
}
