//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Ordered metadata work borrows disjoint original slots instead of moving syntax or recursing through the call stack.

use super::{
    install_aliases, install_source_updates, MetadataObserver, MutableExecutablePlan, QueryPlan,
    RewriteMemory, SQLError, SourcePlan, Walker,
};
use crate::{
    catalog::work::{inline, Work},
    construction::{OrdinaryStack, Stack},
    plan::{
        retirement::construction::{Context, Prefix},
        CTEPlan, CTEPlanBody, CommandPlan, ExpressionPlan, ProjectionPlan, RelationalPlan,
        UnifiedPlan,
    },
};
use std::slice::IterMut;
use uqa_core::memory::ProductionControl;

mod commands;
mod expansion;
mod scoped;

type Memory<'a> = Option<&'a mut RewriteMemory>;
type Result<T, E = SQLError> = std::result::Result<T, E>;

fn field<'a>(memory: Memory<'a>, name: &str) -> Memory<'a> {
    memory.map(|memory| memory.field_mut(name).as_mut().expect("metadata field"))
}

fn fields<'a, const N: usize>(
    memory: Memory<'a>,
    names: [&str; N],
) -> [Option<&'a mut Option<RewriteMemory>>; N] {
    memory.map_or_else(
        || std::array::from_fn(|_| None),
        |memory| memory.fields_mut(names).map(Some),
    )
}

fn present(memory: Option<&mut Option<RewriteMemory>>) -> Memory<'_> {
    memory.map(|memory| memory.as_mut().expect("present metadata field"))
}

struct Elements<'a, T> {
    values: IterMut<'a, T>,
    memory: Option<IterMut<'a, super::super::memory::RewriteField>>,
}

impl<'a, T> Elements<'a, T> {
    fn new(values: &'a mut [T], memory: Memory<'a>) -> Self {
        let count = values.len();
        let memory = memory.map(|memory| {
            let RewriteMemory::Fields { fields, .. } = memory else {
                panic!("metadata vector owns plan fields")
            };
            assert_eq!(count, fields.len(), "metadata vector matches its payload");
            fields.iter_mut()
        });
        Self {
            values: values.iter_mut(),
            memory,
        }
    }

    fn next(&mut self) -> Option<(&'a mut T, Memory<'a>)> {
        let value = self.values.next()?;
        let memory = self.memory.as_mut().map(|memory| {
            memory
                .next()
                .expect("metadata vector item")
                .memory
                .as_mut()
                .expect("owned metadata item")
        });
        Some((value, memory))
    }
}

enum Node<'a> {
    Executable(&'a mut UnifiedPlan, Memory<'a>),
    Query(&'a mut QueryPlan, Memory<'a>),
    Root(&'a mut RelationalPlan, Memory<'a>),
    Source(&'a mut SourcePlan, Memory<'a>),
    Command(&'a mut CommandPlan, Memory<'a>),
    Projections(&'a mut [ProjectionPlan], Memory<'a>),
    CTEs(Elements<'a, CTEPlan>),
    Queries(Elements<'a, QueryPlan>),
    Expressions(Elements<'a, ExpressionPlan>),
}

struct Task<'a> {
    node: Node<'a>,
    cte_command: bool,
}

struct Tasks<'a> {
    pending: Stack<(Task<'a>, usize), 4>,
    depth: usize,
}
impl<'a> Tasks<'a> {
    fn new(control: ProductionControl<'_>) -> Self {
        Self {
            pending: Stack::new(control),
            depth: 0,
        }
    }
    fn pop(&mut self) -> Option<Task<'a>> {
        let (task, depth) = self.pending.pop()?;
        self.depth = depth;
        Some(task)
    }
}

trait Schedule<'a> {
    /// Scoped command visitors resolve the source namespace before scalar inputs.
    const SOURCE_BEFORE_SCALARS: bool = false;
    type Error;
    fn schedule(&mut self, task: Task<'a>, child: bool) -> Result<(), Self::Error>;
}

impl<'a> Schedule<'a> for Tasks<'a> {
    type Error = SQLError;
    fn schedule(&mut self, task: Task<'a>, child: bool) -> Result<()> {
        let depth = self
            .depth
            .checked_add(usize::from(child))
            .ok_or(uqa_core::memory::MemoryError::SizeOverflow)?;
        Ok(self.pending.push((task, depth))?)
    }
}

impl<'a> Schedule<'a> for OrdinaryStack<Task<'a>, 4> {
    type Error = std::convert::Infallible;
    fn schedule(&mut self, task: Task<'a>, _: bool) -> Result<(), Self::Error> {
        if task.visitable() {
            self.push(task);
        }
        Ok(())
    }
}

impl Task<'_> {
    fn visitable(&self) -> bool {
        match &self.node {
            Node::Projections(..) => false,
            Node::Queries(items) => items.values.len() != 0,
            Node::CTEs(items) => items.values.len() != 0,
            Node::Expressions(items) => items.values.len() != 0,
            _ => true,
        }
    }
}

fn push<'a, S: Schedule<'a>>(
    tasks: &mut S,
    node: Node<'a>,
    cte_command: bool,
) -> Result<(), S::Error> {
    tasks.schedule(Task { node, cte_command }, true)
}

fn resume<'a, S: Schedule<'a>>(
    tasks: &mut S,
    node: Node<'a>,
    cte_command: bool,
) -> Result<(), S::Error> {
    tasks.schedule(Task { node, cte_command }, false)
}

impl Walker<'_, '_> {
    pub(super) fn plan(&mut self, plan: &mut MutableExecutablePlan) -> Result<()> {
        let control = self.control;
        inline(plan.apply_metadata_from(self, &control, &mut ()))
    }

    pub(super) fn executable(&mut self, plan: &mut UnifiedPlan, memory: Memory<'_>) -> Result<()> {
        let control = self.control;
        inline(walk(
            Node::Executable(plan, memory),
            None,
            self,
            &control,
            &mut (),
        ))
    }
}

pub(crate) trait MetadataTarget {
    fn apply_metadata_from<W: Work + Send, O: MetadataObserver<W>>(
        &mut self,
        observe: &mut O,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> impl std::future::Future<Output = Result<()>>;
}

impl MutableExecutablePlan {
    fn metadata_root(&mut self, control: &ProductionControl<'_>) -> Node<'_> {
        match self {
            Self::Query(query) => {
                query.assert_owner(control);
                Node::Query(&mut query.query, query.memory.as_mut())
            }
            Self::Command(command) => {
                command.assert_owner(control);
                Node::Command(&mut command.command, command.memory.as_mut())
            }
        }
    }
}

impl MetadataTarget for QueryPlan {
    fn apply_metadata_from<W: Work + Send, O: MetadataObserver<W>>(
        &mut self,
        observe: &mut O,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> impl std::future::Future<Output = Result<()>> {
        walk(Node::Query(self, None), None, observe, control, work)
    }
}

impl MetadataTarget for UnifiedPlan {
    fn apply_metadata_from<W: Work + Send, O: MetadataObserver<W>>(
        &mut self,
        observe: &mut O,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> impl std::future::Future<Output = Result<()>> {
        walk(Node::Executable(self, None), None, observe, control, work)
    }
}

impl MetadataTarget for MutableExecutablePlan {
    fn apply_metadata_from<W: Work + Send, O: MetadataObserver<W>>(
        &mut self,
        observe: &mut O,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> impl std::future::Future<Output = Result<()>> {
        walk(self.metadata_root(control), None, observe, control, work)
    }
}

impl MetadataTarget for Prefix<MutableExecutablePlan> {
    fn apply_metadata_from<W: Work + Send, O: MetadataObserver<W>>(
        &mut self,
        observe: &mut O,
        control: &ProductionControl<'_>,
        work: &mut W,
    ) -> impl std::future::Future<Output = Result<()>> {
        let context = self.context().clone();
        walk(
            self.metadata_root(control),
            Some(context),
            observe,
            control,
            work,
        )
    }
}

fn push_query<'a, S: Schedule<'a>>(
    tasks: &mut S,
    (query, memory): (&'a mut QueryPlan, Memory<'a>),
    cte_command: bool,
) -> Result<(), S::Error> {
    let [ctes, root] = fields(memory, ["ctes", "root"]);
    push(
        tasks,
        Node::Root(&mut query.root, present(root)),
        cte_command,
    )?;
    push(
        tasks,
        Node::CTEs(Elements::new(&mut query.ctes, present(ctes))),
        cte_command,
    )?;
    Ok(())
}

fn start_traversal<'a>(
    root: Node<'a>,
    expands: bool,
    control: &ProductionControl<'_>,
) -> Result<Tasks<'a>> {
    // A bare plan cannot retain the reservations of newly allocated lists.
    if expands
        && control.budget().is_some()
        && matches!(
            root,
            Node::Query(_, None) | Node::Executable(_, None) | Node::Command(_, None)
        )
    {
        return Err(SQLError::Internal(
            "budgeted field expansion requires an owned plan".into(),
        ));
    }
    let mut tasks = Tasks::new(*control);
    push(&mut tasks, root, false)?;
    Ok(tasks)
}

async fn walk<W: Work + Send, O: MetadataObserver<W>>(
    root: Node<'_>,
    context: Option<Context>,
    observe: &mut O,
    control: &ProductionControl<'_>,
    work: &mut W,
) -> Result<()> {
    let mut tasks = start_traversal(root, observe.expands_fields(), control)?;
    while let Some(mut task) = tasks.pop() {
        control.check()?;
        work.checkpoint().await?;
        control.check()?;
        match &mut task.node {
            Node::Query(query, memory) => {
                if observe.mark_relations() {
                    query.relations_bound = true;
                }
                if let Some(update) = observe.query(query, control, work).await? {
                    update
                        .install_from(
                            query,
                            memory.as_deref_mut(),
                            super::replacement::Scope {
                                context: context.as_ref(),
                                depth: tasks.depth,
                            },
                            control,
                            work,
                        )
                        .await?;
                }
                if observe.expands_fields() {
                    expansion::query(query, memory.as_deref_mut(), observe, control)?;
                }
            }
            Node::Source(source, memory) => {
                if let Some(replacement) = observe.source_replacement(source, control, work).await?
                {
                    if let Some(mut discarded) = replacement.install(
                        source,
                        memory.as_deref_mut(),
                        super::replacement::Scope {
                            context: context.as_ref(),
                            depth: tasks.depth,
                        },
                        control,
                    )? {
                        discarded.retire_from(control, work).await?;
                    }
                }
                if let Some(updates) = observe.source(source, control, work).await? {
                    install_source_updates(source, memory.as_deref_mut(), updates, control, work)
                        .await?;
                }
                if observe.expands_fields() {
                    if let SourcePlan::Values { rows, .. } = source {
                        expansion::values(rows, memory.as_deref_mut(), observe, control)?;
                    }
                }
            }
            Node::Command(command, memory) => {
                if observe.expands_fields() {
                    expansion::command(command, memory.as_deref_mut(), observe, control)?;
                }
            }
            Node::Projections(projections, memory) => {
                if let Some(aliases) = observe.projections(projections, control, work).await? {
                    install_aliases(projections, memory.as_deref_mut(), aliases, control, work)
                        .await?;
                }
            }
            Node::Executable(..)
            | Node::Root(..)
            | Node::CTEs(_)
            | Node::Queries(_)
            | Node::Expressions(_) => (),
        }
        task.descend(
            &mut tasks,
            || observe.visit_table_queries(),
            || observe.mark_relations(),
        )?;
    }
    control.check().map_err(Into::into)
}

impl<'a> Task<'a> {
    fn descend<S: Schedule<'a>>(
        self,
        tasks: &mut S,
        table_queries: impl FnOnce() -> bool,
        mark_relations: impl FnOnce() -> bool,
    ) -> Result<(), S::Error> {
        let Self { node, cte_command } = self;
        match node {
            Node::Executable(plan, memory) => {
                let child = match plan {
                    UnifiedPlan::Query(query) => Node::Query(query, field(memory, "query")),
                    UnifiedPlan::Command(command) => {
                        Node::Command(command, field(memory, "command"))
                    }
                };
                push(tasks, child, cte_command)
            }
            Node::Query(query, memory) => push_query(tasks, (query, memory), cte_command),
            Node::Root(root, memory) => push_root(tasks, root, memory, cte_command),
            Node::Source(source, memory) => {
                push_source(tasks, source, memory, cte_command, table_queries())
            }
            Node::Command(command, memory) => {
                commands::push_command(tasks, command, memory, cte_command, mark_relations())
            }
            Node::CTEs(items) => push_cte(tasks, items, cte_command),
            Node::Queries(items) => push_queries(tasks, items, cte_command),
            Node::Expressions(items) => push_expressions(tasks, items, cte_command),
            Node::Projections(..) => Ok(()),
        }
    }
}

impl crate::plan::query_visit::PlanMut<'_> {
    pub(in crate::plan) fn queries<E>(
        self,
        visit: &mut dyn FnMut(&mut QueryPlan) -> Result<bool, E>,
    ) -> Result<(), E> {
        self.visit(visit, &mut |_| {}, true)
    }

    pub(in crate::plan) fn sources(self, visit: &mut dyn FnMut(&mut SourcePlan)) {
        let Ok(()) = self.visit(
            &mut |_| Ok::<_, std::convert::Infallible>(true),
            visit,
            false,
        );
    }

    fn visit<E>(
        self,
        query: &mut dyn FnMut(&mut QueryPlan) -> Result<bool, E>,
        source: &mut dyn FnMut(&mut SourcePlan),
        table_queries: bool,
    ) -> Result<(), E> {
        let node = match self {
            Self::Executable(plan) => Node::Executable(plan, None),
            Self::Command(command) => Node::Command(command, None),
            Self::Query(query) => Node::Query(query, None),
        };
        let mut pending = OrdinaryStack::<_, 4>::ordinary();
        pending.push(Task {
            node,
            cte_command: false,
        });
        while let Some(mut task) = pending.pop() {
            let descend = match &mut task.node {
                Node::Query(value, _) => query(value)?,
                Node::Source(value, _) => {
                    source(value);
                    true
                }
                _ => true,
            };
            if descend {
                let Ok(()) = task.descend(&mut pending, || table_queries, || false);
            }
        }
        Ok(())
    }
}

fn push_expressions<'a, S: Schedule<'a>>(
    tasks: &mut S,
    mut items: Elements<'a, ExpressionPlan>,
    cte_command: bool,
) -> Result<(), S::Error> {
    if let Some((expression, memory)) = items.next() {
        resume(tasks, Node::Expressions(items), cte_command)?;
        push(
            tasks,
            Node::Queries(Elements::new(
                &mut expression.subqueries,
                field(memory, "subqueries"),
            )),
            cte_command,
        )?;
    }
    Ok(())
}

fn push_queries<'a, S: Schedule<'a>>(
    tasks: &mut S,
    mut items: Elements<'a, QueryPlan>,
    cte_command: bool,
) -> Result<(), S::Error> {
    if let Some((query, memory)) = items.next() {
        resume(tasks, Node::Queries(items), cte_command)?;
        push(
            tasks,
            Node::Query(query, field(memory, "query")),
            cte_command,
        )?;
    }
    Ok(())
}

fn push_cte<'a, S: Schedule<'a>>(
    tasks: &mut S,
    mut items: Elements<'a, CTEPlan>,
    cte_command: bool,
) -> Result<(), S::Error> {
    if let Some((cte, memory)) = items.next() {
        resume(tasks, Node::CTEs(items), cte_command)?;
        tasks.schedule(cte_body(&mut cte.body, memory, cte_command), true)?;
    }
    Ok(())
}

fn cte_body<'a>(body: &'a mut CTEPlanBody, memory: Memory<'a>, cte_command: bool) -> Task<'a> {
    let memory = field(memory, "body");
    match body {
        CTEPlanBody::Query(query) => Task {
            node: Node::Query(query, field(memory, "query")),
            cte_command,
        },
        CTEPlanBody::Command(command) => Task {
            node: Node::Command(command, field(memory, "command")),
            cte_command: true,
        },
    }
}

fn push_root<'a, S: Schedule<'a>>(
    tasks: &mut S,
    root: &'a mut RelationalPlan,
    memory: Memory<'a>,
    cte_command: bool,
) -> Result<(), S::Error> {
    match root {
        RelationalPlan::QueryBlock(block) => {
            let memory = field(memory, "block");
            let [projections, source, subqueries] =
                fields(memory, ["projections", "from", "subqueries"]);
            push(
                tasks,
                Node::Queries(Elements::new(&mut block.subqueries, present(subqueries))),
                cte_command,
            )?;
            if let Some(value) = &mut block.from {
                push(
                    tasks,
                    Node::Source(value, field(present(source), "source")),
                    cte_command,
                )?;
            }
            push(
                tasks,
                Node::Projections(&mut block.projections, present(projections)),
                cte_command,
            )?;
        }
        RelationalPlan::SetOp {
            left,
            right,
            subqueries,
            ..
        } => {
            let [left_memory, right_memory, queries] =
                fields(memory, ["left", "right", "subqueries"]);
            push(
                tasks,
                Node::Queries(Elements::new(subqueries, present(queries))),
                cte_command,
            )?;
            push(
                tasks,
                Node::Query(right, field(present(right_memory), "query")),
                cte_command,
            )?;
            push(
                tasks,
                Node::Query(left, field(present(left_memory), "query")),
                cte_command,
            )?;
        }
        RelationalPlan::Values { subqueries, .. } => {
            push(
                tasks,
                Node::Queries(Elements::new(subqueries, field(memory, "subqueries"))),
                cte_command,
            )?;
        }
    }
    Ok(())
}

fn push_source<'a, S: Schedule<'a>>(
    tasks: &mut S,
    source: &'a mut SourcePlan,
    memory: Memory<'a>,
    cte_command: bool,
    visit_table_queries: bool,
) -> Result<(), S::Error> {
    match source {
        SourcePlan::Join { left, right, .. } => {
            let [left_memory, right_memory] = fields(memory, ["left", "right"]);
            push(
                tasks,
                Node::Source(right, field(present(right_memory), "source")),
                cte_command,
            )?;
            push(
                tasks,
                Node::Source(left, field(present(left_memory), "source")),
                cte_command,
            )?;
        }
        SourcePlan::Subquery { body, .. } => {
            push(
                tasks,
                Node::Query(body, field(field(memory, "body"), "query")),
                cte_command,
            )?;
        }
        SourcePlan::Table {
            executable_query: Some(body),
            ..
        } if visit_table_queries => {
            push(
                tasks,
                Node::Query(body, field(field(memory, "executable_query"), "query")),
                cte_command,
            )?;
        }
        _ => (),
    }
    Ok(())
}
