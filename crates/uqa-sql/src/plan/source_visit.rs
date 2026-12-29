//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed source traversal includes nested queries, CTEs and command inputs.

use super::{
    command_children::CommandInputs, CTEPlan, CommandPlan, QueryPlan, RelationalPlan, SourcePlan,
    UnifiedPlan,
};
use crate::{
    construction::{OrdinaryStack, Stack},
    ir::observation::Decision,
    SQLError,
};
use uqa_core::memory::ProductionControl;

impl<'a> super::PlanRef<'a> {
    pub fn visit_sources(&self, visit: &mut dyn FnMut(&'a SourcePlan)) {
        SourceTree::from(*self).visit_sources(visit);
    }
}

impl UnifiedPlan {
    pub fn visit_sources<'a>(&'a self, visit: &mut dyn FnMut(&'a SourcePlan)) {
        super::PlanRef::from(self).visit_sources(visit);
    }
}

impl QueryPlan {
    pub fn visit_sources<'a>(&'a self, visit: &mut dyn FnMut(&'a SourcePlan)) {
        SourceTree::Query(self).visit_sources(visit);
    }
}

/// Visit the ranges owned by a mutation and its query-valued inputs.
pub fn visit_mutation_sources<'a>(
    ctes: &'a [CTEPlan],
    queries: impl IntoIterator<Item = &'a QueryPlan>,
    source: Option<&'a SourcePlan>,
    visit: &mut dyn FnMut(&'a SourcePlan),
) {
    for cte in ctes {
        super::PlanRef::from(&cte.body).visit_sources(visit);
    }
    for query in queries {
        query.visit_sources(visit);
    }
    if let Some(source) = source {
        SourceTree::Source(source).visit_sources(visit);
    }
}

#[derive(Clone, Copy)]
pub(crate) enum SourceTree<'a> {
    Query(&'a QueryPlan),
    Command(&'a CommandPlan),
    Source(&'a SourcePlan),
}

impl<'a> From<super::PlanRef<'a>> for SourceTree<'a> {
    fn from(plan: super::PlanRef<'a>) -> Self {
        match plan {
            super::PlanRef::Query(query) => Self::Query(query),
            super::PlanRef::Command(command) => Self::Command(command),
        }
    }
}

enum Frame<'a> {
    Tree(SourceTree<'a>),
    BodyInputs(SourceTree<'a>),
    Queries(&'a [QueryPlan]),
    CTEs(&'a [CTEPlan], usize),
    EndScope,
    Arguments(&'a [super::ExpressionPlan]),
}

enum Visit<'a> {
    Node(SourceTree<'a>),
    Begin(&'a [CTEPlan]),
    Visible(&'a [CTEPlan]),
    End,
}

/// The read-only API can propagate any visitor error. A request also owns the
/// spill capacity for pending siblings and can fail before visiting them.
trait Pending<'a, E> {
    fn schedule(&mut self, frame: Frame<'a>) -> Result<(), E>;
    fn take(&mut self) -> Option<Frame<'a>>;
    fn queries(&mut self, queries: &'a [QueryPlan]) -> Result<(), E> {
        if !queries.is_empty() {
            self.schedule(Frame::Queries(queries))?;
        }
        Ok(())
    }
}

impl<'a, E> Pending<'a, E> for OrdinaryStack<Frame<'a>, 1> {
    fn schedule(&mut self, frame: Frame<'a>) -> Result<(), E> {
        self.push(frame);
        Ok(())
    }
    fn take(&mut self) -> Option<Frame<'a>> {
        self.pop()
    }
}

impl<'a> Pending<'a, SQLError> for Stack<Frame<'a>, 1> {
    fn schedule(&mut self, frame: Frame<'a>) -> Result<(), SQLError> {
        Ok(self.push(frame)?)
    }
    fn take(&mut self) -> Option<Frame<'a>> {
        self.pop()
    }
}

impl<'a> SourceTree<'a> {
    fn visit_sources(self, visit: &mut dyn FnMut(&'a SourcePlan)) {
        let Ok(_) = self.try_visit(&mut |node| {
            if let Self::Source(source) = node {
                visit(source);
            }
            Ok::<_, std::convert::Infallible>(Decision::Descend)
        });
    }

    /// Visit in source declaration order. A command can own its own classification
    /// and prune its inputs. A match or callback error leaves later siblings unread.
    pub(crate) fn try_visit<E>(
        self,
        visit: &mut dyn FnMut(Self) -> Result<Decision, E>,
    ) -> Result<bool, E> {
        Self::visit_from(Frame::Tree(self), visit)
    }

    /// Visit the inputs of an owner whose WITH declarations have already
    /// been visited. Descendants retain their own declaration lists.
    pub(crate) fn try_visit_body_inputs<E>(
        self,
        visit: &mut dyn FnMut(Self) -> Result<Decision, E>,
    ) -> Result<bool, E> {
        Self::visit_from(Frame::BodyInputs(self), visit)
    }

    fn visit_from<E>(
        start: Frame<'a>,
        visit: &mut dyn FnMut(Self) -> Result<Decision, E>,
    ) -> Result<bool, E> {
        Self::walk::<false, E>(start, &mut OrdinaryStack::<_, 1>::ordinary(), |event| {
            let Visit::Node(node) = event else {
                unreachable!("unscoped visit")
            };
            visit(node)
        })
    }

    pub(crate) fn try_visit_with_control(
        self,
        control: ProductionControl<'_>,
        visit: &mut dyn FnMut(Self) -> Result<Decision, SQLError>,
    ) -> Result<bool, SQLError> {
        Self::walk::<false, _>(
            Frame::Tree(self),
            &mut Stack::<_, 1>::new(control),
            |event| {
                let Visit::Node(node) = event else {
                    unreachable!("unscoped visit")
                };
                control.check()?;
                visit(node)
            },
        )
    }

    /// Borrow the enclosing WITH lists in lexical order, exposing only preceding
    /// siblings while visiting a nonrecursive definition.
    pub(crate) fn try_visit_scoped(
        self,
        control: ProductionControl<'_>,
        mut visit: impl FnMut(Self, &[&'a [CTEPlan]]) -> Result<Decision, SQLError>,
    ) -> Result<bool, SQLError> {
        let mut scopes = uqa_core::memory::ProductionSmallVec::<[&[CTEPlan]; 2]>::new(control);
        Self::walk::<true, _>(
            Frame::Tree(self),
            &mut Stack::<_, 1>::new(control),
            |event| {
                control.check()?;
                match event {
                    Visit::Node(node) => return visit(node, &scopes),
                    Visit::Begin(ctes) => scopes.push(ctes)?,
                    Visit::Visible(ctes) => *scopes.last_mut().expect("enclosing WITH") = ctes,
                    Visit::End => {
                        scopes.pop();
                    }
                }
                Ok(Decision::Descend)
            },
        )
    }

    fn walk<const SCOPED: bool, E>(
        start: Frame<'a>,
        pending: &mut impl Pending<'a, E>,
        mut visit: impl FnMut(Visit<'a>) -> Result<Decision, E>,
    ) -> Result<bool, E> {
        pending.schedule(start)?;
        while let Some(current) = pending.take() {
            match current {
                Frame::BodyInputs(tree) => tree.push_body_inputs(pending)?,
                Frame::Tree(tree) => {
                    if SCOPED {
                        let ctes = tree.ctes();
                        if !ctes.is_empty() {
                            visit(Visit::Begin(ctes))?;
                            pending.schedule(Frame::EndScope)?;
                        }
                    }
                    match visit(Visit::Node(tree))? {
                        Decision::Stop => return Ok(true),
                        Decision::Prune => {}
                        Decision::Descend => tree.push_children(pending)?,
                    }
                }
                Frame::EndScope => {
                    visit(Visit::End)?;
                }
                Frame::CTEs(ctes, index) => {
                    if let Some(cte) = ctes.get(index) {
                        if SCOPED {
                            visit(Visit::Visible(if cte.recursive {
                                ctes
                            } else {
                                &ctes[..index]
                            }))?;
                        }
                        if SCOPED || index + 1 < ctes.len() {
                            pending.schedule(Frame::CTEs(ctes, index + 1))?;
                        }
                        pending.schedule(Frame::Tree(super::PlanRef::from(&cte.body).into()))?;
                    } else {
                        visit(Visit::Visible(ctes))?;
                    }
                }
                Frame::Queries(queries) => {
                    if let Some((query, tail)) = queries.split_first() {
                        pending.queries(tail)?;
                        pending.schedule(Frame::Tree(Self::Query(query)))?;
                    }
                }
                Frame::Arguments(arguments) => {
                    if let Some((argument, tail)) = arguments.split_first() {
                        if !tail.is_empty() {
                            pending.schedule(Frame::Arguments(tail))?;
                        }
                        pending.queries(&argument.subqueries)?;
                    }
                }
            }
        }
        Ok(false)
    }

    pub(crate) fn ctes(self) -> &'a [CTEPlan] {
        match self {
            Self::Query(query) => &query.ctes,
            Self::Command(command) => command.ctes(),
            Self::Source(_) => &[],
        }
    }

    fn push_children<E>(self, pending: &mut impl Pending<'a, E>) -> Result<(), E> {
        self.push_body_inputs(pending)?;
        let ctes = self.ctes();
        if !ctes.is_empty() {
            pending.schedule(Frame::CTEs(ctes, 0))?;
        }
        Ok(())
    }

    fn push_body_inputs<E>(self, pending: &mut impl Pending<'a, E>) -> Result<(), E> {
        match self {
            Self::Query(query) => match &query.root {
                RelationalPlan::QueryBlock(block) => {
                    pending.queries(&block.subqueries)?;
                    if let Some(source) = &block.from {
                        pending.schedule(Frame::Tree(Self::Source(source)))?;
                    }
                }
                RelationalPlan::SetOp {
                    left,
                    right,
                    subqueries,
                    ..
                } => {
                    pending.queries(subqueries)?;
                    pending.schedule(Frame::Tree(Self::Query(right)))?;
                    pending.schedule(Frame::Tree(Self::Query(left)))?;
                }
                RelationalPlan::Values { subqueries, .. } => pending.queries(subqueries)?,
            },
            Self::Command(command) => match command.command_inputs() {
                CommandInputs::Plan(plan) => pending.schedule(Frame::Tree(plan.into()))?,
                CommandInputs::Arguments(arguments) => {
                    if !arguments.is_empty() {
                        pending.schedule(Frame::Arguments(arguments))?;
                    }
                }
                CommandInputs::Mutation(command) => {
                    if let Some(source) = command.source_input() {
                        pending.schedule(Frame::Tree(Self::Source(source)))?;
                    }
                    let (first, queries) = command.query_input_parts();
                    pending.queries(queries)?;
                    if let Some(query) = first {
                        pending.schedule(Frame::Tree(Self::Query(query)))?;
                    }
                }
                CommandInputs::None => {}
            },
            Self::Source(SourcePlan::Subquery { body, .. }) => {
                pending.schedule(Frame::Tree(Self::Query(body)))?;
            }
            Self::Source(SourcePlan::Join { left, right, .. }) => {
                pending.schedule(Frame::Tree(Self::Source(right)))?;
                pending.schedule(Frame::Tree(Self::Source(left)))?;
            }
            Self::Source(_) => {}
        }
        Ok(())
    }
}

impl UnifiedPlan {
    pub fn visit_sources_mut(&mut self, visit: &mut dyn FnMut(&mut SourcePlan)) {
        super::query_visit::PlanMut::Executable(self).sources(visit);
    }
}
