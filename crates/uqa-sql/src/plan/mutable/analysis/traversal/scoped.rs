//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Borrow names from CTE declarations while the ordinary metadata worklist visits their disjoint bodies.

use super::{
    cte_body, Node, OrdinaryStack, ProductionControl, Result, Schedule, Task, UnifiedPlan,
};
use crate::plan::{ScopedPlanVisitor, SourcePlan};
use uqa_core::memory::ProductionSmallVec;

enum Step<'a> {
    Visit(Task<'a>),
    Declare(&'a str),
    Leave { start: usize, len: usize },
}

struct Scoped<'a> {
    pending: OrdinaryStack<Step<'a>, 8>,
}

impl<'a> Schedule<'a> for Scoped<'a> {
    const SOURCE_BEFORE_SCALARS: bool = true;
    type Error = std::convert::Infallible;

    fn schedule(&mut self, task: Task<'a>, _: bool) -> Result<(), Self::Error> {
        if task.visitable() {
            self.pending.push(Step::Visit(task));
        }
        Ok(())
    }
}

impl UnifiedPlan {
    pub fn visit_scoped_mut(&mut self, visitor: &mut dyn ScopedPlanVisitor) -> Result<()> {
        let mut work = Scoped {
            pending: OrdinaryStack::ordinary(),
        };
        let mut names = ProductionSmallVec::<[&str; 4]>::new(ProductionControl::uncontrolled());
        let mut start = 0;
        work.pending.push(Step::Visit(Task {
            node: Node::Executable(self, None),
            cte_command: false,
        }));
        while let Some(step) = work.pending.pop() {
            let mut task = match step {
                Step::Visit(task) => task,
                Step::Declare(name) => {
                    names.push(name)?;
                    continue;
                }
                Step::Leave { start: outer, len } => {
                    start = outer;
                    while names.len() > len {
                        names.pop();
                    }
                    continue;
                }
            };
            if let Node::CTEs(items) = task.node {
                let recursive = items.values.as_slice().iter().any(|cte| cte.recursive);
                for cte in items.values.rev() {
                    if recursive {
                        names.push(&cte.name)?;
                    } else {
                        work.pending.push(Step::Declare(&cte.name));
                    }
                    work.pending
                        .push(Step::Visit(cte_body(&mut cte.body, None, task.cte_command)));
                }
                continue;
            }
            let visible = |name: &str| names[start..].contains(&name);
            let boundary = Step::Leave {
                start,
                len: names.len(),
            };
            match &mut task.node {
                Node::Command(command, _) => {
                    if !visitor.command(command, &visible)? {
                        continue;
                    }
                    if !command.ctes().is_empty() {
                        work.pending.push(boundary);
                    }
                }
                Node::Query(query, _) if !query.ctes.is_empty() => work.pending.push(boundary),
                Node::Source(source, _) => {
                    if !visitor.source(source, &visible)? {
                        continue;
                    }
                    // A stored view has its own namespace. A CTE expansion inherits the caller's.
                    if let SourcePlan::Table {
                        name,
                        executable_query: Some(_),
                        ..
                    } = source
                    {
                        if !crate::semantics::cte_reference_name(name)
                            .is_some_and(|name| visible(&name))
                        {
                            work.pending.push(boundary);
                            start = names.len();
                        }
                    }
                }
                _ => (),
            }
            let Ok(()) = task.descend(&mut work, || true, || false);
        }
        Ok(())
    }
}
