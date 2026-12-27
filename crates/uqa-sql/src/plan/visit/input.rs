//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordinary and resumable scalar observation use one explicit plan traversal. Slice tails and child iterators preserve source order across yields.

use super::{CTEPlan, CTEPlanBody, CommandPlan, QueryPlan, RelationalPlan, ScalarExpr, SourcePlan};
use crate::{
    catalog::work::Work,
    construction::{OrdinaryStack, Stack},
    ir::{
        children::Scope,
        observation::{visit_all, ScalarObserver},
    },
    plan::{
        command_children::CommandInputs, query::ExpressionOrder, ExpressionPlan, InsertPlan,
        PlanRef,
    },
    semantics::view_rewrite::DeferredOuterRewrite,
    SQLError,
};
use uqa_core::memory::ProductionControl;

enum ScalarGroup<'a> {
    Empty,
    Scalar(&'a ScalarExpr),
    Local(&'a RelationalPlan),
    Source(&'a SourcePlan),
    Mutation(&'a CommandPlan),
    InsertTargets(&'a InsertPlan),
    InsertRows(&'a InsertPlan),
    InsertResults(&'a InsertPlan),
}

/// Run the caller's body for each borrowed root or empty-field checkpoint. The
/// same field iterators can be drained immediately or suspended between steps.
macro_rules! scalar_steps {
    ($group:expr, |$step:ident| $apply:block) => {{
        macro_rules! steps {
            ($items:expr) => {
                for $step in $items $apply
            };
        }
        match $group {
            ScalarGroup::Empty => {}
            ScalarGroup::Scalar(root) => {
                let $step = Some(root);
                $apply
            }
            ScalarGroup::Local(RelationalPlan::QueryBlock(block)) => {
                steps!(block.expression_steps(ExpressionOrder::Visit));
            }
            ScalarGroup::Local(RelationalPlan::SetOp { order_by, limit, offset, .. }) => {
                for scalar in order_by.iter().map(|order| &order.expr)
                    .chain(limit.as_deref()).chain(offset.as_deref())
                {
                    let $step = Some(scalar);
                    $apply
                }
            }
            ScalarGroup::Local(RelationalPlan::Values { rows, .. }) => {
                for row in rows {
                    let $step: Option<&ScalarExpr> = None;
                    $apply
                    for scalar in row {
                        let $step = Some(scalar);
                        $apply
                    }
                }
            }
            ScalarGroup::Source(source) => { steps!(source.expression_inputs().1); }
            ScalarGroup::Mutation(command) => { steps!(command.expression_steps()); }
            ScalarGroup::InsertTargets(insert) => { steps!(insert.target_steps()); }
            ScalarGroup::InsertRows(insert) => { steps!(insert.row_steps()); }
            ScalarGroup::InsertResults(insert) => { steps!(insert.result_steps()); }
        }
    }};
}

impl<'a> ScalarGroup<'a> {
    fn try_visit<E>(self, visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>) -> Result<(), E> {
        scalar_steps!(self, |step| {
            if let Some(root) = step {
                visit(root)?;
            }
        });
        Ok(())
    }
}

pub(super) fn visit_local_roots<'a, E>(
    root: &'a RelationalPlan,
    visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
) -> Result<(), E> {
    ScalarGroup::Local(root).try_visit(visit)
}

/// A plan or source whose scalar roots belong to the caller for its whole visit.
pub(super) enum ScalarInput<'a> {
    Plan(PlanRef<'a>),
    Source(&'a SourcePlan),
}

impl<'a> ScalarInput<'a> {
    pub(super) fn try_visit<E>(
        self,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
    ) -> Result<(), E> {
        self.visit_roots(
            MutationOrder::Visit,
            visit,
            OrdinaryStack::ordinary(),
            DeferredOuterRewrite::expressions,
        )
    }

    fn visit_roots<E, D: Iterator<Item = &'a ExpressionPlan>>(
        self,
        order: MutationOrder,
        visit: &mut dyn FnMut(&'a ScalarExpr) -> Result<(), E>,
        mut nodes: impl Pending<Node<'a, D>, E>,
        replacements: impl Fn(&'a DeferredOuterRewrite) -> D,
    ) -> Result<(), E> {
        nodes.schedule(match self {
            Self::Plan(plan) => Node::Plan(plan),
            Self::Source(source) => Node::Source(source),
        })?;
        while let Some(node) = nodes.next() {
            expand(node, &mut nodes, order, &replacements)?.try_visit(visit)?;
        }
        Ok(())
    }
}

enum Node<'a, D> {
    Plan(PlanRef<'a>),
    Root(&'a RelationalPlan),
    Local(&'a RelationalPlan),
    Source(&'a SourcePlan),
    SourceExpressions(&'a SourcePlan),
    CTEs(&'a [CTEPlan]),
    Queries(&'a [QueryPlan]),
    Rewrites(&'a [DeferredOuterRewrite]),
    Replacements(D),
    Parameters(&'a [ExpressionPlan]),
    Command(&'a CommandPlan),
    MutationExpressions(&'a CommandPlan),
    InsertResults(&'a InsertPlan),
    Scalar(&'a ScalarExpr),
}

const INLINE_FRAMES: usize = 4;
type Nodes<'a, D> = Stack<Node<'a, D>, INLINE_FRAMES>;

trait Pending<T, E> {
    fn schedule(&mut self, node: T) -> Result<(), E>;
    fn next(&mut self) -> Option<T>;
}

impl<T, E> Pending<T, E> for OrdinaryStack<T, INLINE_FRAMES> {
    fn schedule(&mut self, node: T) -> Result<(), E> {
        self.push(node);
        Ok(())
    }
    fn next(&mut self) -> Option<T> {
        self.pop()
    }
}

impl<T> Pending<T, SQLError> for Stack<T, INLINE_FRAMES> {
    fn schedule(&mut self, node: T) -> Result<(), SQLError> {
        Ok(self.push(node)?)
    }
    fn next(&mut self) -> Option<T> {
        self.pop()
    }
}

pub(crate) async fn visit_scalar_nodes_with_work<W: Work + Send>(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    work: &mut W,
    visit: &mut impl ScalarObserver,
) -> Result<(), SQLError> {
    walk(plan, control, work, visit, MutationOrder::Visit).await
}

/// Preserve the order of stored-definition diagnostics when a mutation interleaves scalar roots, WITH queries and its input relation.
pub(crate) async fn visit_stored_definition_scalars<W: Work + Send>(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    work: &mut W,
    visit: &mut impl ScalarObserver,
) -> Result<(), SQLError> {
    walk(plan, control, work, visit, MutationOrder::Definition).await
}

/// Observe borrowed roots in definition order, including mutation targets,
/// query inputs and RETURNING expressions at their original positions.
pub(crate) fn visit_definition_scalar_roots(
    plan: PlanRef<'_>,
    visit: &mut dyn FnMut(&ScalarExpr) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    ScalarInput::Plan(plan).visit_roots(
        MutationOrder::Definition,
        visit,
        Nodes::new(ProductionControl::uncontrolled()),
        DeferredOuterRewrite::expressions,
    )
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum MutationOrder {
    Visit,
    Definition,
}

async fn walk<W: Work + Send>(
    plan: PlanRef<'_>,
    control: &ProductionControl<'_>,
    work: &mut W,
    visit: &mut impl ScalarObserver,
    order: MutationOrder,
) -> Result<(), SQLError> {
    let mut nodes = Nodes::new(*control);
    nodes.push(Node::Plan(plan))?;
    while let Some(node) = nodes.pop() {
        checkpoint(control, work).await?;
        let group = expand(node, &mut nodes, order, DeferredOuterRewrite::expressions)?;
        scalar_steps!(group, |step| {
            if let Some(root) = step {
                expression(root, control, work, visit).await?;
            } else {
                checkpoint(control, work).await?;
            }
        });
    }
    Ok(())
}

fn expand<'a, E, D: Iterator<Item = &'a ExpressionPlan>>(
    node: Node<'a, D>,
    nodes: &mut impl Pending<Node<'a, D>, E>,
    order: MutationOrder,
    replacements: impl FnOnce(&'a DeferredOuterRewrite) -> D,
) -> Result<ScalarGroup<'a>, E> {
    match node {
        Node::Plan(PlanRef::Query(query)) => {
            nodes.schedule(Node::Root(&query.root))?;
            if !query.ctes.is_empty() {
                nodes.schedule(Node::CTEs(&query.ctes))?;
            }
        }
        Node::Plan(PlanRef::Command(command)) => {
            nodes.schedule(Node::Command(command))?;
            if !command.ctes().is_empty() {
                nodes.schedule(Node::CTEs(command.ctes()))?;
            }
            if order == MutationOrder::Definition {
                if let CommandPlan::Insert(insert) = command {
                    return Ok(ScalarGroup::InsertTargets(insert));
                }
            }
        }
        Node::Root(root) => push_root(root, nodes)?,
        Node::Local(root) => return Ok(ScalarGroup::Local(root)),
        Node::Source(source) => {
            if let SourcePlan::Subquery { body, .. } = source {
                nodes.schedule(Node::Plan(PlanRef::Query(body)))?;
            } else {
                let (children, _) = source.expression_inputs();
                nodes.schedule(Node::SourceExpressions(source))?;
                for child in children.into_iter().rev().flatten() {
                    nodes.schedule(Node::Source(child))?;
                }
            }
        }
        Node::SourceExpressions(source) => {
            return Ok(ScalarGroup::Source(source));
        }
        Node::CTEs(ctes) => {
            push_cte(ctes, nodes)?;
        }
        Node::Queries(queries) => {
            if let Some((first, tail)) = queries.split_first() {
                if !tail.is_empty() {
                    nodes.schedule(Node::Queries(tail))?;
                }
                nodes.schedule(Node::Plan(PlanRef::Query(first)))?;
            }
        }
        Node::Rewrites(rewrites) => {
            if let Some((rewrite, tail)) = rewrites.split_first() {
                nodes.schedule(Node::Rewrites(tail))?;
                nodes.schedule(Node::Replacements(replacements(rewrite)))?;
            }
        }
        Node::Replacements(mut entries) => {
            if let Some(value) = entries.next() {
                nodes.schedule(Node::Replacements(entries))?;
                push_expression(value, nodes)?;
            }
        }
        Node::Parameters(params) => {
            if let Some((param, tail)) = params.split_first() {
                nodes.schedule(Node::Parameters(tail))?;
                push_expression(param, nodes)?;
            }
        }
        Node::Command(command) => {
            return command_group(command, nodes, order);
        }
        Node::MutationExpressions(command) => {
            return Ok(ScalarGroup::Mutation(command));
        }
        Node::InsertResults(insert) => {
            return Ok(ScalarGroup::InsertResults(insert));
        }
        Node::Scalar(root) => return Ok(ScalarGroup::Scalar(root)),
    }
    Ok(ScalarGroup::Empty)
}

fn command_group<'a, D, E>(
    command: &'a CommandPlan,
    nodes: &mut impl Pending<Node<'a, D>, E>,
    order: MutationOrder,
) -> Result<ScalarGroup<'a>, E> {
    match command.command_inputs() {
        CommandInputs::Plan(plan) => nodes.schedule(Node::Plan(plan))?,
        CommandInputs::Arguments(args) => nodes.schedule(Node::Parameters(args))?,
        CommandInputs::None => {}
        CommandInputs::Mutation(CommandPlan::Insert(insert))
            if order == MutationOrder::Definition =>
        {
            if !insert.subqueries.is_empty() {
                nodes.schedule(Node::Queries(&insert.subqueries))?;
            }
            nodes.schedule(Node::InsertResults(insert))?;
            if let Some(source) = &insert.source {
                nodes.schedule(Node::Plan(PlanRef::Query(source)))?;
            }
            return Ok(ScalarGroup::InsertRows(insert));
        }
        CommandInputs::Mutation(command) => {
            if order == MutationOrder::Visit {
                if let Some(source) = command.source_input() {
                    nodes.schedule(Node::Source(source))?;
                }
            }
            let (first, queries) = command.query_input_parts();
            if !queries.is_empty() {
                nodes.schedule(Node::Queries(queries))?;
            }
            if let Some(first) = first {
                nodes.schedule(Node::Plan(PlanRef::Query(first)))?;
            }
            if order == MutationOrder::Definition {
                nodes.schedule(Node::MutationExpressions(command))?;
                if let Some(source) = command.source_input() {
                    nodes.schedule(Node::Source(source))?;
                }
            } else {
                return Ok(ScalarGroup::Mutation(command));
            }
        }
    }
    Ok(ScalarGroup::Empty)
}

fn push_cte<'a, D, E>(
    ctes: &'a [CTEPlan],
    nodes: &mut impl Pending<Node<'a, D>, E>,
) -> Result<(), E> {
    if let Some((cte, tail)) = ctes.split_first() {
        if !tail.is_empty() {
            nodes.schedule(Node::CTEs(tail))?;
        }
        if let Some(cycle) = &cte.cycle {
            nodes.schedule(Node::Scalar(&cycle.mark_default))?;
            nodes.schedule(Node::Scalar(&cycle.mark_value))?;
        }
        nodes.schedule(Node::Plan(match &cte.body {
            CTEPlanBody::Query(query) => PlanRef::Query(query),
            CTEPlanBody::Command(command) => PlanRef::Command(command),
        }))?;
    }
    Ok(())
}

fn push_expression<'a, D, E>(
    value: &'a ExpressionPlan,
    nodes: &mut impl Pending<Node<'a, D>, E>,
) -> Result<(), E> {
    if !value.subqueries.is_empty() {
        nodes.schedule(Node::Queries(&value.subqueries))?;
    }
    nodes.schedule(Node::Scalar(&value.scalar))?;
    Ok(())
}

fn push_root<'a, D, E>(
    root: &'a RelationalPlan,
    nodes: &mut impl Pending<Node<'a, D>, E>,
) -> Result<(), E> {
    let queries = match root {
        RelationalPlan::QueryBlock(block) => &block.subqueries,
        RelationalPlan::SetOp { subqueries, .. } | RelationalPlan::Values { subqueries, .. } => {
            subqueries
        }
    };
    if !queries.is_empty() {
        nodes.schedule(Node::Queries(queries))?;
    }
    nodes.schedule(Node::Local(root))?;
    match root {
        RelationalPlan::QueryBlock(block) => {
            if let Some(source) = &block.from {
                nodes.schedule(Node::Source(source))?;
            }
            if !block.deferred_outer_rewrites.is_empty() {
                nodes.schedule(Node::Rewrites(&block.deferred_outer_rewrites))?;
            }
        }
        RelationalPlan::SetOp { left, right, .. } => {
            nodes.schedule(Node::Plan(PlanRef::Query(right)))?;
            nodes.schedule(Node::Plan(PlanRef::Query(left)))?;
        }
        RelationalPlan::Values { .. } => (),
    }
    Ok(())
}

async fn expression<W: Work + Send>(
    root: &ScalarExpr,
    control: &ProductionControl<'_>,
    work: &mut W,
    visit: &mut impl ScalarObserver,
) -> Result<(), SQLError> {
    if root.children(Scope::Complete).len() == 0 {
        checkpoint(control, work).await?;
        return visit.scalar(root, work).await;
    }
    visit_all(root, control, work, visit).await
}

async fn checkpoint<W: Work>(
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<(), SQLError> {
    control.check()?;
    work.checkpoint().await?;
    control.check()?;
    Ok(())
}
