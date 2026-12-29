//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Dependent queries suspend their caller's lexical scope and scalar cursor. Keep the pending
//! path under production control and inspect siblings only after the selected child returns.

use super::{
    cte_output_columns, expression_has_external_reference, insert,
    memory::{copy_ctes, extend_scopes, Analysis, CTEs, Columns},
    outputs::{admits_preceding, source_scope_in_namespace},
    query_output_columns, source_scope, Buffer, QueryPlan, QueryScope, RelationColumns,
    RelationalPlan, SQLError, ScalarExpr, SourcePlan,
};
use crate::{
    catalog::resolution::RelationLookupMode, construction::Stack, ir::observation::ScalarWalk,
    plan::CTEPlan,
};
use std::sync::Arc;
use uqa_core::memory::ProductionControl;

pub(super) enum Task<'p> {
    Query(&'p QueryPlan),
    Definitions(&'p [CTEPlan], &'p RelationalPlan),
    Publish(&'p CTEPlan, Columns),
    Leave {
        mode: RelationLookupMode,
        start: usize,
        local_ctes: bool,
    },
    Output(&'p RelationalPlan),
    Source(&'p SourcePlan, &'p [QueryPlan], bool),
    Right(&'p SourcePlan, &'p [QueryPlan]),
    Predicate(&'p SourcePlan, &'p [QueryPlan]),
    Truncate(usize),
    Scalar(&'p ScalarExpr, &'p [QueryPlan]),
    Resume,
}

struct Namespace<'a> {
    scopes: &'a mut Buffer<QueryScope>,
    preceding: Buffer<QueryScope>,
    start: usize,
    ctes: CTEs,
    parents: Stack<CTEs>,
    mode: RelationLookupMode,
}

type Tasks<'p> = Stack<Task<'p>, 4>;

impl Namespace<'_> {
    fn enter<'p>(
        &mut self,
        context: Analysis<'_, '_>,
        query: &'p QueryPlan,
        tasks: &mut Tasks<'p>,
    ) -> Result<(), SQLError> {
        let control = &context.control;
        let local_ctes = !query.ctes.is_empty();
        tasks.push(Task::Leave {
            mode: self.mode,
            start: self.start,
            local_ctes,
        })?;
        self.mode = query.relation_lookup_mode();
        self.start = self.preceding.len();
        if local_ctes {
            let local = copy_ctes(&self.ctes, control)?;
            self.parents
                .push(std::mem::replace(&mut self.ctes, local))?;
            if query.ctes.iter().any(|cte| cte.recursive) {
                for cte in &query.ctes {
                    let columns = RelationColumns::declared(&cte.columns, control)?;
                    self.publish(cte, columns.share(control)?, control)?;
                }
            }
        }
        tasks.push(Task::Definitions(&query.ctes, &query.root))?;
        Ok(())
    }

    fn publish(
        &mut self,
        cte: &CTEPlan,
        columns: Columns,
        control: &ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        insert(
            &mut self.ctes,
            control.copy_text(&cte.name)?,
            columns,
            control,
        )
    }

    fn definitions<'p>(
        &mut self,
        context: Analysis<'_, '_>,
        definitions: &'p [CTEPlan],
        root: &'p RelationalPlan,
        tasks: &mut Tasks<'p>,
    ) -> Result<bool, SQLError> {
        if let Some((cte, rest)) = definitions.split_first() {
            let control = &context.control;
            let columns =
                cte_output_columns(context, cte, &self.ctes, self.scopes)?.share(control)?;
            if cte.recursive {
                self.publish(cte, Arc::clone(&columns), control)?;
            }
            let Some(query) = cte.body.query() else {
                return Ok(true);
            };
            tasks.push(Task::Definitions(rest, root))?;
            tasks.push(Task::Publish(cte, columns))?;
            tasks.push(Task::Query(query))?;
        } else {
            tasks.push(Task::Output(root))?;
            match root {
                RelationalPlan::QueryBlock(block) => {
                    if let Some(source) = &block.from {
                        tasks.push(Task::Source(source, &block.subqueries, false))?;
                    }
                }
                RelationalPlan::SetOp { left, right, .. } => {
                    tasks.push(Task::Query(right))?;
                    tasks.push(Task::Query(left))?;
                }
                RelationalPlan::Values { .. } => {}
            }
        }
        Ok(false)
    }

    fn output<'p>(
        &mut self,
        context: Analysis<'_, '_>,
        root: &'p RelationalPlan,
        tasks: &mut Tasks<'p>,
    ) -> Result<Inputs<'p>, SQLError> {
        let control = &context.control;
        let (scope, subqueries) = match root {
            RelationalPlan::QueryBlock(block) => {
                let scope = match &block.from {
                    Some(source) => source_scope(context, source, &self.ctes, self.scopes)?,
                    None => QueryScope::empty(control)?,
                };
                (scope, &block.subqueries)
            }
            RelationalPlan::SetOp {
                left, subqueries, ..
            } => (
                QueryScope::relation(
                    None,
                    query_output_columns(context, left, &self.ctes, self.scopes)?,
                    control,
                )?,
                subqueries,
            ),
            RelationalPlan::Values { subqueries, .. } => (QueryScope::empty(control)?, subqueries),
        };
        tasks.push(Task::Truncate(self.scopes.len()))?;
        self.scopes.push(scope, control)?;
        Ok(Inputs::Output(root, subqueries))
    }

    fn source<'p>(
        &mut self,
        context: Analysis<'_, '_>,
        source: &'p SourcePlan,
        arena: &'p [QueryPlan],
        lateral: bool,
        tasks: &mut Tasks<'p>,
    ) -> Result<Option<Inputs<'p>>, SQLError> {
        if admits_preceding(source, lateral) && self.preceding.len() > self.start {
            tasks.push(Task::Truncate(self.scopes.len()))?;
            extend_scopes(self.scopes, &self.preceding[self.start..], &context.control)?;
        }
        match source {
            SourcePlan::Join { left, .. } => {
                tasks.push(Task::Right(source, arena))?;
                tasks.push(Task::Source(left, arena, false))?;
            }
            SourcePlan::Subquery { body, .. } => tasks.push(Task::Query(body))?,
            SourcePlan::Function { .. }
            | SourcePlan::FunctionGroup { .. }
            | SourcePlan::Values { .. } => return Ok(Some(Inputs::Source(source, arena))),
            SourcePlan::RetainedRows(_) | SourcePlan::Table { .. } => {}
        }
        Ok(None)
    }

    fn right<'p>(
        &mut self,
        context: Analysis<'_, '_>,
        join: &'p SourcePlan,
        arena: &'p [QueryPlan],
        tasks: &mut Tasks<'p>,
    ) -> Result<(), SQLError> {
        let SourcePlan::Join {
            left,
            right,
            lateral,
            ..
        } = join
        else {
            unreachable!("join continuation")
        };
        let left = source_scope_in_namespace(
            context,
            left,
            &self.ctes,
            self.scopes,
            &self.preceding[self.start..],
            false,
        )?;
        self.preceding.push(left, &context.control)?;
        tasks.push(Task::Predicate(join, arena))?;
        tasks.push(Task::Source(right, arena, *lateral))?;
        Ok(())
    }

    fn predicate<'p>(
        &mut self,
        context: Analysis<'_, '_>,
        join: &'p SourcePlan,
        arena: &'p [QueryPlan],
        tasks: &mut Tasks<'p>,
    ) -> Result<Option<Inputs<'p>>, SQLError> {
        let SourcePlan::Join {
            right, lateral, on, ..
        } = join
        else {
            unreachable!("join continuation")
        };
        let Some(on) = on else {
            self.preceding.pop();
            return Ok(None);
        };
        let right = source_scope_in_namespace(
            context,
            right,
            &self.ctes,
            self.scopes,
            &self.preceding[self.start..],
            *lateral,
        )?;
        let left = self
            .preceding
            .pop()
            .expect("right input retains its left sibling");
        tasks.push(Task::Truncate(self.scopes.len()))?;
        self.scopes.push(left, &context.control)?;
        self.scopes.push(right, &context.control)?;
        Ok(Some(Inputs::Scalar(on, arena)))
    }
}

enum Inputs<'p> {
    Output(&'p RelationalPlan, &'p [QueryPlan]),
    Source(&'p SourcePlan, &'p [QueryPlan]),
    Scalar(&'p ScalarExpr, &'p [QueryPlan]),
}

struct Cursor<'p, I> {
    expressions: I,
    arena: &'p [QueryPlan],
    nodes: Option<ScalarWalk<'p>>,
}

impl<'p> Inputs<'p> {
    fn cursor(self) -> Cursor<'p, impl Iterator<Item = &'p ScalarExpr>> {
        let mut block = None;
        let mut orders = None;
        let mut limit = None;
        let mut offset = None;
        let mut rows = None;
        let mut source = None;
        let mut scalar = None;
        let arena = match self {
            Self::Output(root, arena) => {
                match root {
                    RelationalPlan::QueryBlock(query) => block = Some(query),
                    RelationalPlan::SetOp {
                        order_by,
                        limit: count,
                        offset: start,
                        ..
                    } => {
                        orders = Some(order_by);
                        limit = count.as_deref();
                        offset = start.as_deref();
                    }
                    RelationalPlan::Values { rows: values, .. } => rows = Some(values),
                }
                arena
            }
            Self::Source(item, arena) => {
                source = Some(item);
                arena
            }
            Self::Scalar(expr, arena) => {
                scalar = Some(expr);
                arena
            }
        };
        let expressions = block
            .into_iter()
            .flat_map(|query| query.query_expressions())
            .chain(orders.into_iter().flatten().map(|order| &order.expr))
            .chain(limit)
            .chain(offset)
            .chain(rows.into_iter().flatten().flatten())
            .chain(source.into_iter().flat_map(SourcePlan::local_expressions))
            .chain(scalar);
        Cursor {
            expressions,
            arena,
            nodes: None,
        }
    }
}

enum Step<'p> {
    External,
    Child(&'p QueryPlan),
    Complete,
}

impl<'p, I: Iterator<Item = &'p ScalarExpr>> Cursor<'p, I> {
    fn advance(
        &mut self,
        scopes: &[QueryScope],
        control: &ProductionControl<'_>,
    ) -> Result<Step<'p>, SQLError> {
        loop {
            if let Some(nodes) = &mut self.nodes {
                while let Some(node) = nodes.next(control)? {
                    if let Some(index) = crate::semantics::subquery_reference(node) {
                        let child = self.arena.get(index).ok_or_else(|| {
                            SQLError::Internal(format!(
                                "missing scalar subquery {index} during correlation analysis"
                            ))
                        })?;
                        return Ok(Step::Child(child));
                    }
                }
            }
            let Some(expression) = self.expressions.next() else {
                return Ok(Step::Complete);
            };
            if expression_has_external_reference(expression, scopes, control)? {
                return Ok(Step::External);
            }
            self.nodes = Some(ScalarWalk::new(expression, control)?);
        }
    }
}

pub(super) fn references_outer(
    context: Analysis<'_, '_>,
    initial: Task<'_>,
    scopes: &mut Buffer<QueryScope>,
    ctes: CTEs,
) -> Result<bool, SQLError> {
    let depth = scopes.len();
    let control = &context.control;
    let mut namespace = Namespace {
        scopes,
        preceding: Buffer::new(control),
        start: 0,
        ctes,
        parents: Stack::new(*control),
        mode: context.resolution.lookup_mode(),
    };
    let mut tasks = Tasks::new(*control);
    let mut cursors = Stack::<_, 0>::new(*control);
    tasks.push(initial)?;
    let result = (|| {
        while !tasks.is_empty() {
            let mode = namespace.mode;
            let found = context.in_lookup_mode(mode, |context| {
                while namespace.mode == mode {
                    control.check()?;
                    let Some(task) = tasks.pop() else { break };
                    let mut cursor = match task {
                        Task::Query(plan) => {
                            namespace.enter(context, plan, &mut tasks)?;
                            continue;
                        }
                        Task::Definitions(definitions, root) => {
                            if namespace.definitions(context, definitions, root, &mut tasks)? {
                                return Ok(true);
                            }
                            continue;
                        }
                        Task::Publish(cte, columns) => {
                            namespace.publish(cte, columns, control)?;
                            continue;
                        }
                        Task::Leave {
                            mode: old,
                            start,
                            local_ctes,
                        } => {
                            if local_ctes {
                                namespace.ctes =
                                    namespace.parents.pop().expect("saved CTE namespace");
                            }
                            namespace.start = start;
                            namespace.mode = old;
                            continue;
                        }
                        Task::Output(root) => namespace.output(context, root, &mut tasks)?.cursor(),
                        Task::Source(source, arena, lateral) => {
                            let Some(inputs) =
                                namespace.source(context, source, arena, lateral, &mut tasks)?
                            else {
                                continue;
                            };
                            inputs.cursor()
                        }
                        Task::Right(join, arena) => {
                            namespace.right(context, join, arena, &mut tasks)?;
                            continue;
                        }
                        Task::Predicate(join, arena) => {
                            let Some(inputs) =
                                namespace.predicate(context, join, arena, &mut tasks)?
                            else {
                                continue;
                            };
                            inputs.cursor()
                        }
                        Task::Truncate(length) => {
                            while namespace.scopes.len() > length {
                                namespace.scopes.pop();
                            }
                            continue;
                        }
                        Task::Scalar(expr, arena) => Inputs::Scalar(expr, arena).cursor(),
                        Task::Resume => cursors.pop().expect("suspended scalar inputs"),
                    };
                    match cursor.advance(namespace.scopes, control)? {
                        Step::External => return Ok(true),
                        Step::Child(query) => {
                            cursors.push(cursor)?;
                            tasks.push(Task::Resume)?;
                            tasks.push(Task::Query(query))?;
                        }
                        Step::Complete => {}
                    }
                }
                Ok(false)
            })?;
            if found {
                return Ok(true);
            }
        }
        Ok(false)
    })();
    while scopes.len() > depth {
        scopes.pop();
    }
    result
}
