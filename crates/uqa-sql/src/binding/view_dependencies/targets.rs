//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind borrowed relation targets in lexical order while preserving the caller's error and completed edits.

use crate::{
    construction::OrdinaryStack,
    plan::{CTEPlan, CTEPlanBody, CommandPlan, QueryPlan, RelationalPlan, SourcePlan},
};
use std::collections::BTreeSet;
use uqa_core::RelationIdentity;

pub(super) enum Root<'a> {
    Query(&'a mut QueryPlan),
    Relational(&'a mut RelationalPlan),
    Source(&'a mut SourcePlan),
    Body(&'a mut CTEPlanBody),
}

enum Step<'a> {
    Bind(Root<'a>),
    Queries(&'a mut [QueryPlan]),
    CTEs(&'a mut [CTEPlan]),
    Publish(&'a str),
    Leave(usize),
    Complete(&'a mut bool),
}

struct Walk<'a> {
    pending: OrdinaryStack<Step<'a>, 2>,
    visible: BTreeSet<&'a str>,
    published: Vec<&'a str>,
}

impl<'a> Walk<'a> {
    fn publish(&mut self, name: &'a str) {
        if self.visible.insert(name) {
            self.published.push(name);
        }
    }

    fn scope(&mut self, ctes: &'a mut [CTEPlan], body: impl FnOnce(&mut Self)) {
        if ctes.is_empty() {
            body(self);
            return;
        }
        self.pending.push(Step::Leave(self.published.len()));
        body(self);
        if ctes.iter().any(|cte| cte.recursive) {
            // All sibling names are visible before the first recursive body is bound.
            for cte in ctes.iter_mut().rev() {
                self.publish(&cte.name);
                self.pending.push(Step::Bind(Root::Body(&mut cte.body)));
            }
        } else {
            self.pending.push(Step::CTEs(ctes));
        }
    }

    fn queries(&mut self, queries: &'a mut [QueryPlan]) {
        if !queries.is_empty() {
            self.pending.push(Step::Queries(queries));
        }
    }

    fn relational(&mut self, root: &'a mut RelationalPlan) {
        match root {
            RelationalPlan::QueryBlock(block) => {
                self.queries(&mut block.subqueries);
                if let Some(source) = &mut block.from {
                    self.pending.push(Step::Bind(Root::Source(source)));
                }
            }
            RelationalPlan::SetOp {
                left,
                right,
                subqueries,
                ..
            } => {
                self.queries(subqueries);
                self.pending.push(Step::Bind(Root::Query(right)));
                self.pending.push(Step::Bind(Root::Query(left)));
            }
            RelationalPlan::Values { subqueries, .. } => self.queries(subqueries),
        }
    }

    fn command<E>(
        &mut self,
        command: &'a mut CommandPlan,
        resolve: &mut impl FnMut(&str, bool) -> Result<String, E>,
    ) -> Result<(), E> {
        if let Some(target) = command.stored_mutation_target() {
            let name = resolve(target.name, target.lookup_descendants)?;
            *command
                .mutation_target_mut()
                .expect("selected mutation target") = name;
        }
        command.mark_stored_cte_target_bound();
        if let Some(inputs) = command.mutation_children_mut() {
            self.scope(inputs.ctes, |walk| {
                walk.queries(inputs.subqueries);
                if let Some(query) = inputs.query {
                    walk.pending.push(Step::Bind(Root::Query(query)));
                }
                if let Some(source) = inputs.source {
                    walk.pending.push(Step::Bind(Root::Source(source)));
                }
            });
        }
        Ok(())
    }

    fn source<E>(
        &mut self,
        source: &'a mut SourcePlan,
        inherited: &BTreeSet<String>,
        resolve: &mut impl FnMut(&str, bool) -> Result<String, E>,
    ) -> Result<(), E> {
        match source {
            SourcePlan::RetainedRows(_) => {}
            SourcePlan::Table {
                name,
                qualifier,
                include_descendants,
                ..
            } => {
                let reference = RelationIdentity::parse_reference(name);
                if qualifier.is_empty() {
                    qualifier.rename(reference.as_ref().map_or(name, |(_, relation)| relation));
                }
                let is_cte = reference.is_ok_and(|(schema, relation)| {
                    schema.is_none()
                        && (inherited.contains(&relation)
                            || self.visible.contains(relation.as_str()))
                });
                if !is_cte {
                    *name = resolve(name, *include_descendants)?;
                }
            }
            SourcePlan::Join { left, right, .. } => {
                self.pending.push(Step::Bind(Root::Source(right)));
                self.pending.push(Step::Bind(Root::Source(left)));
            }
            SourcePlan::Subquery { body, .. } => self.pending.push(Step::Bind(Root::Query(body))),
            SourcePlan::Function {
                name,
                output_name,
                relations,
                ..
            } => {
                if output_name.is_empty() {
                    *output_name = RelationIdentity::parse_reference(name)
                        .map_or_else(|_| name.to_string(), |(_, function)| function);
                }
                if let Some(relations) = relations {
                    relations.left = resolve(&relations.left, false)?;
                    relations.right = resolve(&relations.right, false)?;
                }
            }
            SourcePlan::FunctionGroup { functions, .. } => {
                for function in functions {
                    if function.output_name.is_empty() {
                        function.output_name = RelationIdentity::parse_reference(&function.name)
                            .map_or_else(|_| function.name.to_string(), |(_, name)| name);
                    }
                    if let Some(relations) = &mut function.relations {
                        relations.left = resolve(&relations.left, false)?;
                        relations.right = resolve(&relations.right, false)?;
                    }
                }
            }
            SourcePlan::Values { .. } => {}
        }
        Ok(())
    }
}

pub(super) fn bind<E>(
    root: Root<'_>,
    inherited: &BTreeSet<String>,
    resolve: &mut impl FnMut(&str, bool) -> Result<String, E>,
) -> Result<(), E> {
    let mut walk = Walk {
        pending: OrdinaryStack::ordinary(),
        visible: BTreeSet::new(),
        published: Vec::new(),
    };
    walk.pending.push(Step::Bind(root));
    while let Some(step) = walk.pending.pop() {
        match step {
            Step::Publish(name) => walk.publish(name),
            Step::Leave(mark) => {
                for name in walk.published.drain(mark..) {
                    walk.visible.remove(name);
                }
            }
            Step::Complete(bound) => *bound = true,
            Step::CTEs(ctes) => {
                if let Some((cte, rest)) = ctes.split_first_mut() {
                    if !rest.is_empty() {
                        walk.pending.push(Step::CTEs(rest));
                    }
                    walk.pending.push(Step::Publish(&cte.name));
                    walk.pending.push(Step::Bind(Root::Body(&mut cte.body)));
                }
            }
            Step::Queries(queries) => {
                if let Some((query, rest)) = queries.split_first_mut() {
                    walk.queries(rest);
                    walk.pending.push(Step::Bind(Root::Query(query)));
                }
            }
            Step::Bind(Root::Query(query)) => {
                walk.scope(&mut query.ctes, |walk| {
                    walk.pending
                        .push(Step::Complete(&mut query.relations_bound));
                    walk.pending
                        .push(Step::Bind(Root::Relational(&mut query.root)));
                });
            }
            Step::Bind(Root::Relational(root)) => walk.relational(root),
            Step::Bind(Root::Body(CTEPlanBody::Query(query))) => {
                walk.pending.push(Step::Bind(Root::Query(query)));
            }
            Step::Bind(Root::Body(CTEPlanBody::Command(command))) => {
                walk.command(command, resolve)?;
            }
            Step::Bind(Root::Source(source)) => walk.source(source, inherited, resolve)?,
        }
    }
    Ok(())
}

#[cfg(test)]
mod tests;
