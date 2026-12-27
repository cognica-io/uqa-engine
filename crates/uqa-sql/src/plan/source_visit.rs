//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrowed source traversal includes nested queries, CTEs and command inputs.

use super::{
    command_children::CommandInputs, CTEPlan, CTEPlanBody, CommandPlan, QueryPlan, RelationalPlan,
    SourcePlan, UnifiedPlan,
};
use crate::ir::observation::Decision;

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
    Queries(&'a [QueryPlan]),
    CTEs(&'a [CTEPlan]),
    Arguments(&'a [super::ExpressionPlan]),
}

/// A single child can replace its parent directly. Only unvisited siblings
/// need a heap allocation.
#[derive(Default)]
struct Pending<'a> {
    next: Option<Frame<'a>>,
    siblings: Vec<Frame<'a>>,
}

impl<'a> Pending<'a> {
    fn push(&mut self, frame: Frame<'a>) {
        if let Some(sibling) = self.next.replace(frame) {
            self.siblings.push(sibling);
        }
    }

    fn pop(&mut self) -> Option<Frame<'a>> {
        self.next.take().or_else(|| self.siblings.pop())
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
        let mut pending = Pending::default();
        pending.push(Frame::Tree(self));
        while let Some(current) = pending.pop() {
            match current {
                Frame::Tree(tree) => match visit(tree)? {
                    Decision::Stop => return Ok(true),
                    Decision::Prune => {}
                    Decision::Descend => tree.push_children(&mut pending),
                },
                Frame::CTEs(ctes) => {
                    if let Some((cte, tail)) = ctes.split_first() {
                        if !tail.is_empty() {
                            pending.push(Frame::CTEs(tail));
                        }
                        pending.push(Frame::Tree(super::PlanRef::from(&cte.body).into()));
                    }
                }
                Frame::Queries(queries) => {
                    if let Some((query, tail)) = queries.split_first() {
                        push_queries(&mut pending, tail);
                        pending.push(Frame::Tree(Self::Query(query)));
                    }
                }
                Frame::Arguments(arguments) => {
                    if let Some((argument, tail)) = arguments.split_first() {
                        if !tail.is_empty() {
                            pending.push(Frame::Arguments(tail));
                        }
                        push_queries(&mut pending, &argument.subqueries);
                    }
                }
            }
        }
        Ok(false)
    }

    fn push_children(self, pending: &mut Pending<'a>) {
        match self {
            Self::Query(query) => {
                match &query.root {
                    RelationalPlan::QueryBlock(block) => {
                        push_queries(pending, &block.subqueries);
                        if let Some(source) = &block.from {
                            pending.push(Frame::Tree(Self::Source(source)));
                        }
                    }
                    RelationalPlan::SetOp {
                        left,
                        right,
                        subqueries,
                        ..
                    } => {
                        push_queries(pending, subqueries);
                        pending.push(Frame::Tree(Self::Query(right)));
                        pending.push(Frame::Tree(Self::Query(left)));
                    }
                    RelationalPlan::Values { subqueries, .. } => push_queries(pending, subqueries),
                }
                if !query.ctes.is_empty() {
                    pending.push(Frame::CTEs(&query.ctes));
                }
            }
            Self::Command(command) => match command.command_inputs() {
                CommandInputs::Plan(plan) => pending.push(Frame::Tree(plan.into())),
                CommandInputs::Arguments(arguments) => {
                    if !arguments.is_empty() {
                        pending.push(Frame::Arguments(arguments));
                    }
                }
                CommandInputs::Mutation(command) => {
                    if let Some(source) = command.source_input() {
                        pending.push(Frame::Tree(Self::Source(source)));
                    }
                    let (first, queries) = command.query_input_parts();
                    push_queries(pending, queries);
                    if let Some(query) = first {
                        pending.push(Frame::Tree(Self::Query(query)));
                    }
                    if !command.ctes().is_empty() {
                        pending.push(Frame::CTEs(command.ctes()));
                    }
                }
                CommandInputs::None => {}
            },
            Self::Source(SourcePlan::Subquery { body, .. }) => {
                pending.push(Frame::Tree(Self::Query(body)));
            }
            Self::Source(SourcePlan::Join { left, right, .. }) => {
                pending.push(Frame::Tree(Self::Source(right)));
                pending.push(Frame::Tree(Self::Source(left)));
            }
            Self::Source(_) => {}
        }
    }
}

fn push_queries<'a>(pending: &mut Pending<'a>, queries: &'a [QueryPlan]) {
    if !queries.is_empty() {
        pending.push(Frame::Queries(queries));
    }
}

impl UnifiedPlan {
    pub fn visit_sources_mut(&mut self, visit: &mut dyn FnMut(&mut SourcePlan)) {
        match self {
            Self::Query(query) => query.visit_sources_mut(visit),
            Self::Command(command) => visit_command_mut(command, visit),
        }
    }
}

pub(super) fn visit_command_mut(command: &mut CommandPlan, visit: &mut dyn FnMut(&mut SourcePlan)) {
    match command {
        CommandPlan::CreateView { query, .. }
        | CommandPlan::CreateTableAs { query, .. }
        | CommandPlan::CreateMaterializedView { query, .. }
        | CommandPlan::DeclareCursor { query, .. } => {
            query.visit_sources_mut(visit);
            return;
        }
        CommandPlan::Explain { body, .. } | CommandPlan::Prepare { body, .. } => {
            body.visit_sources_mut(visit);
            return;
        }
        CommandPlan::Execute { params, .. } | CommandPlan::Call { args: params, .. } => {
            for input in params {
                for query in &mut input.subqueries {
                    query.visit_sources_mut(visit);
                }
            }
            return;
        }
        _ => {}
    }
    if let Some(ctes) = command.ctes_mut() {
        for cte in ctes {
            match &mut cte.body {
                CTEPlanBody::Query(query) => query.visit_sources_mut(visit),
                CTEPlanBody::Command(command) => visit_command_mut(command, visit),
            }
        }
    }
    for query in command.query_inputs_mut() {
        query.visit_sources_mut(visit);
    }
    if let Some(source) = command.source_input_mut() {
        super::rewrite::visit_source(source, visit);
    }
}
