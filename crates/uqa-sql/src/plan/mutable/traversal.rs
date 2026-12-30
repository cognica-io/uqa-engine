//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Consuming query visitation retains the existing ownership order and can stop at a query root.

use super::{
    CommandQuerySlot, MutableCommandPlan, MutableExecutablePlan, MutableQueryPlan,
    MutableSourcePlan, QueryChildSlot, SourceChildSlot,
};
use crate::{
    plan::{CommandPlan, RelationalPlan, SourcePlan},
    SQLError,
};
use uqa_core::memory::ProductionControl;

type Visitor<'a> = dyn FnMut(MutableQueryPlan) -> Result<(MutableQueryPlan, bool), SQLError> + 'a;

impl MutableExecutablePlan {
    /// Visit query owners in pre-order. The callback's boolean selects whether to recurse into the returned query's owned children.
    pub fn map_queries_while(
        self,
        control: &ProductionControl<'_>,
        visit: &mut Visitor<'_>,
    ) -> Result<Self, SQLError> {
        self.map_queries_with_workspace(control, control, visit)
    }

    /// Charge traversal frames to the request even for caller-owned plan storage.
    pub fn map_queries_with_workspace(
        self,
        storage: &ProductionControl<'_>,
        work: &ProductionControl<'_>,
        visit: &mut Visitor<'_>,
    ) -> Result<Self, SQLError> {
        Ok(match self {
            Self::Query(query) => {
                Self::Query(query.map_queries_with_workspace(storage, work, visit)?)
            }
            Self::Command(command) => {
                Self::Command(command.map_queries_with_workspace(storage, work, visit)?)
            }
        })
    }
}

impl crate::plan::QueryPlan {
    /// Edit each caller-owned query before and after its set operands and scalar
    /// inputs. A failed edit returns the partially edited tree to its caller.
    pub(in crate::plan) fn edit_input_arenas<S>(
        &mut self,
        state: &mut S,
        mut enter: impl FnMut(&mut S, &mut Self) -> Result<(), SQLError>,
        mut complete: impl FnMut(&mut S, &mut Self) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let control = ProductionControl::uncontrolled();
        let mut progress = (state, Ok(()));
        self.edit_uncontrolled(|root| {
            root.walk_inputs(
                &control,
                &control,
                &mut progress,
                |(_, result)| result.is_ok(),
                |(state, result), mut query, _| {
                    *result = enter(state, &mut query.query);
                    let inputs = query.root_inputs();
                    Ok((query, inputs))
                },
                |(state, result), mut query| {
                    *result = complete(state, &mut query.query);
                    Ok(query)
                },
            )
        })?;
        progress.1
    }
}

impl MutableQueryPlan {
    /// Visit inputs of the relational root in evaluation order, after its CTEs
    /// and sources. Each scalar arena is private to one query.
    pub fn root_inputs(&self) -> impl Iterator<Item = QueryChildSlot> {
        let set = matches!(self.root, RelationalPlan::SetOp { .. });
        set.then_some([QueryChildSlot::Left, QueryChildSlot::Right])
            .into_iter()
            .flatten()
            .chain((0..self.scalar_subqueries().len()).map(QueryChildSlot::Subquery))
    }

    /// The query block, VALUES or set operation owns this scalar arena.
    pub fn scalar_subqueries(&self) -> &[crate::plan::QueryPlan] {
        match &self.root {
            RelationalPlan::QueryBlock(block) => &block.subqueries,
            RelationalPlan::SetOp { subqueries, .. }
            | RelationalPlan::Values { subqueries, .. } => subqueries,
        }
    }

    /// Rewrite a query and its selected children in one traversal frame.
    /// The entry callback receives the original slot
    /// (None for the root) and selects slots in the resulting query. Completion
    /// runs after the last selected input returns to its original owner.
    pub fn try_map_query_inputs<I, E>(
        self,
        storage: &ProductionControl<'_>,
        work: &ProductionControl<'_>,
        mut enter: impl FnMut(Self, Option<QueryChildSlot>) -> Result<(Self, I), E>,
        mut complete: impl FnMut(Self) -> Result<Self, E>,
    ) -> Result<Self, E>
    where
        I: Iterator<Item = QueryChildSlot>,
        E: From<SQLError>,
    {
        self.walk_inputs(
            storage,
            work,
            &mut (),
            |()| true,
            |(), input, slot| enter(input, slot),
            |(), input| complete(input),
        )
    }

    fn walk_inputs<I, E, S>(
        self,
        storage: &ProductionControl<'_>,
        work: &ProductionControl<'_>,
        state: &mut S,
        active: impl Fn(&S) -> bool,
        mut enter: impl FnMut(&mut S, Self, Option<QueryChildSlot>) -> Result<(Self, I), E>,
        mut complete: impl FnMut(&mut S, Self) -> Result<Self, E>,
    ) -> Result<Self, E>
    where
        I: Iterator<Item = QueryChildSlot>,
        E: From<SQLError>,
    {
        // A single parent fits inline as it does in the source traversal.
        // Only suspended ancestors beyond it require a workspace allocation.
        let mut parents: crate::construction::Stack<(Self, I, QueryChildSlot), 1> =
            crate::construction::Stack::new(*work);
        let mut open = |state: &mut S, query: Self, slot| {
            query.assert_owner(storage);
            storage.check().map_err(SQLError::from)?;
            work.check().map_err(SQLError::from)?;
            let (query, inputs) = enter(state, query, slot)?;
            query.assert_owner(storage);
            work.check().map_err(SQLError::from)?;
            Ok::<_, E>((query, inputs))
        };
        let (mut query, mut inputs) = open(state, self, None)?;
        while active(state) {
            if let Some(slot) = inputs.next() {
                let child = query.query_slot(slot).take();
                parents
                    .push((query, inputs, slot))
                    .map_err(SQLError::from)?;
                (query, inputs) = open(state, child, Some(slot))?;
            } else {
                let child = complete(state, query)?;
                child.assert_owner(storage);
                work.check().map_err(SQLError::from)?;
                let Some((mut parent, pending, slot)) = parents.pop() else {
                    return Ok(child);
                };
                parent.query_slot(slot).restore(child);
                query = parent;
                inputs = pending;
            }
        }
        // A borrowed edit may stop in either callback. Reattach untouched
        // siblings and completed edits without visiting another input.
        while let Some((mut parent, _, slot)) = parents.pop() {
            parent.query_slot(slot).restore(query);
            query = parent;
        }
        Ok(query)
    }

    pub fn map_queries_while(
        self,
        control: &ProductionControl<'_>,
        visit: &mut Visitor<'_>,
    ) -> Result<Self, SQLError> {
        self.map_queries_with_workspace(control, control, visit)
    }

    fn map_queries_with_workspace(
        self,
        control: &ProductionControl<'_>,
        work: &ProductionControl<'_>,
        visit: &mut Visitor<'_>,
    ) -> Result<Self, SQLError> {
        self.try_map_query_inputs(
            control,
            work,
            |query, _| {
                let (mut query, descend) = visit(query)?;
                query.assert_owner(control);
                work.check()?;
                if descend {
                    for index in 0..query.ctes.len() {
                        query = query.map_cte(index, control, |body| {
                            body.map_queries_with_workspace(control, work, visit)
                        })?;
                    }
                    if matches!(query.root, RelationalPlan::QueryBlock(_)) {
                        query = query.map_source(control, |source| {
                            source_queries(source, control, work, visit)
                        })?;
                    }
                }
                let inputs = descend.then(|| query.root_inputs());
                Ok((query, inputs.into_iter().flatten()))
            },
            Ok,
        )
    }
}

impl MutableCommandPlan {
    pub fn map_queries_while(
        self,
        control: &ProductionControl<'_>,
        visit: &mut Visitor<'_>,
    ) -> Result<Self, SQLError> {
        self.map_queries_with_workspace(control, control, visit)
    }

    fn map_queries_with_workspace(
        mut self,
        control: &ProductionControl<'_>,
        work: &ProductionControl<'_>,
        visit: &mut Visitor<'_>,
    ) -> Result<Self, SQLError> {
        self.assert_owner(control);
        control.check()?;
        work.check()?;
        match &*self {
            CommandPlan::CreateView { .. }
            | CommandPlan::CreateTableAs { .. }
            | CommandPlan::CreateMaterializedView { .. }
            | CommandPlan::DeclareCursor { .. } => {
                return self.map_query_body(control, |query| {
                    query.map_queries_with_workspace(control, work, visit)
                });
            }
            CommandPlan::Explain { .. } | CommandPlan::Prepare { .. } => {
                return self.map_executable_body(control, |body| {
                    body.map_queries_with_workspace(control, work, visit)
                });
            }
            CommandPlan::Call { args, .. } => {
                let count = args.len();
                for argument in 0..count {
                    let CommandPlan::Call { args, .. } = &*self else {
                        unreachable!()
                    };
                    for query in 0..args[argument].subqueries.len() {
                        self = self.map_query_child(
                            CommandQuerySlot::CallArgumentSubquery { argument, query },
                            control,
                            |query| query.map_queries_with_workspace(control, work, visit),
                        )?;
                    }
                }
                return Ok(self);
            }
            CommandPlan::Execute { params, .. } => {
                let count = params.len();
                for parameter in 0..count {
                    let CommandPlan::Execute { params, .. } = &*self else {
                        unreachable!()
                    };
                    for query in 0..params[parameter].subqueries.len() {
                        self = self.map_query_child(
                            CommandQuerySlot::ExecuteParameterSubquery { parameter, query },
                            control,
                            |query| query.map_queries_with_workspace(control, work, visit),
                        )?;
                    }
                }
                return Ok(self);
            }
            _ => {}
        }
        for index in 0..self.ctes().len() {
            self = self.map_cte(index, control, |body| {
                body.map_queries_with_workspace(control, work, visit)
            })?;
        }
        let (insert, count) = match &*self {
            CommandPlan::Insert(plan) => (plan.source.is_some(), plan.subqueries.len()),
            CommandPlan::Update(plan) => (false, plan.subqueries.len()),
            CommandPlan::Delete(plan) => (false, plan.subqueries.len()),
            CommandPlan::Merge(plan) => (false, plan.subqueries.len()),
            _ => (false, 0),
        };
        if insert {
            self = self.map_query_child(CommandQuerySlot::InsertSource, control, |query| {
                query.map_queries_with_workspace(control, work, visit)
            })?;
        }
        for index in 0..count {
            self = self.map_query_child(CommandQuerySlot::Subquery(index), control, |query| {
                query.map_queries_with_workspace(control, work, visit)
            })?;
        }
        self.map_source(control, |source| {
            source_queries(source, control, work, visit)
        })
    }
}

fn source_queries(
    mut source: MutableSourcePlan,
    control: &ProductionControl<'_>,
    work: &ProductionControl<'_>,
    visit: &mut Visitor<'_>,
) -> Result<MutableSourcePlan, SQLError> {
    work.check()?;
    match &*source {
        SourcePlan::Subquery { .. }
        | SourcePlan::Table {
            executable_query: Some(_),
            ..
        } => source.map_query(control, |query| {
            query.map_queries_with_workspace(control, work, visit)
        }),
        SourcePlan::Join { .. } => {
            source = source.map_child(SourceChildSlot::Left, control, |source| {
                source_queries(source, control, work, visit)
            })?;
            source.map_child(SourceChildSlot::Right, control, |source| {
                source_queries(source, control, work, visit)
            })
        }
        _ => Ok(source),
    }
}
