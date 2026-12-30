//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Stored routine selection visits the FROM declarations before their scalar
//! query children and binds each projection after its children are complete.

use super::{
    QueryPlan, RelationalPlan, RoutineResolution, RowSchema, SQLError, SQLParam, SchemaScope,
    SourceScope, SourceSubqueries, SubqueryScopes,
};
use crate::{
    binding::{ctes::CTEScopeStack, type_resolution::StoredQueryOutputs},
    catalog::work::Work,
    construction::Stack,
    plan::{retirement::empty_query, QueryChildSlot},
};
use std::{array, mem, ops::Range};

struct Children {
    operands: Option<array::IntoIter<QueryChildSlot, 2>>,
    slots: Range<usize>,
    outputs: StoredQueryOutputs,
    source: Option<(SubqueryScopes, RowSchema)>,
}

impl Children {
    fn next(&mut self, outer: Option<&RowSchema>) -> Option<(QueryChildSlot, Option<RowSchema>)> {
        if let Some(slot) = self.operands.as_mut().and_then(Iterator::next) {
            return Some((slot, outer.cloned()));
        }
        let slot = self.slots.next()?;
        let input = self.source.as_ref().map_or(outer, |(scopes, fallback)| {
            Some(scopes.input(slot, fallback))
        });
        Some((QueryChildSlot::Subquery(slot), input.cloned()))
    }
}

struct Parent {
    query: QueryPlan,
    slot: QueryChildSlot,
    outer: Option<RowSchema>,
    ctes: CTEScopeStack,
    children: Children,
}

struct Binding<'a> {
    scope: &'a mut SchemaScope,
    query: &'a mut QueryPlan,
    outer: Option<RowSchema>,
    ctes: Option<CTEScopeStack>,
    parents: Stack<Parent>,
}

impl Binding<'_> {
    async fn enter<W: Work + Send>(
        &mut self,
        routines: &dyn RoutineResolution,
        params: &[SQLParam],
        work: &mut W,
    ) -> Result<Children, SQLError> {
        work.checkpoint().await?;
        self.scope.control().check()?;
        self.ctes = Some(
            self.scope
                .bind_cte_routine_schemas(
                    routines,
                    &mut self.query.ctes,
                    params,
                    self.outer.as_ref(),
                    work,
                )
                .await?
                .into_previous(),
        );
        let outer = self.outer.as_ref();
        let (operands, slots, source) = match &mut self.query.root {
            RelationalPlan::QueryBlock(block) => {
                let mut scopes =
                    SubqueryScopes::new(block.subqueries.len(), &self.scope.control())?;
                if let Some(source) = block.from.as_mut() {
                    self.scope
                        .bind_source_routines_in_scope_with_work(
                            routines,
                            source,
                            &mut SourceSubqueries {
                                plans: &block.subqueries,
                                scopes: &mut scopes,
                            },
                            params,
                            SourceScope::new(outer),
                            work,
                        )
                        .await?;
                }
                let schema = match block.from.as_mut() {
                    Some(source) => {
                        self.scope
                            .bind_source_for_execution_with_work(
                                routines,
                                source,
                                &block.subqueries,
                                params,
                                outer,
                                work,
                            )
                            .await?
                    }
                    None => RowSchema::default(),
                };
                let control = self.scope.control();
                let source = crate::binding::analysis::with_query_source_columns_with_control(
                    &schema, block, &control,
                )?;
                let input =
                    crate::binding::overlay_outer_schema_with_control(&source, outer, &control)?;
                (None, block.subqueries.len(), Some((scopes, input)))
            }
            RelationalPlan::SetOp { subqueries, .. } => (
                Some([QueryChildSlot::Left, QueryChildSlot::Right].into_iter()),
                subqueries.len(),
                None,
            ),
            RelationalPlan::Values { subqueries, .. } => (None, subqueries.len(), None),
        };
        Ok(Children {
            operands,
            slots: 0..slots,
            outputs: StoredQueryOutputs::new(&self.scope.control()),
            source,
        })
    }

    fn leave(&mut self) {
        if let Some(ctes) = self.ctes.take() {
            self.scope.restore_cte_schemas(ctes);
        }
    }

    fn restore(&mut self, parent: Parent) -> Children {
        let child = mem::replace(self.query, parent.query);
        *parent.slot.query_mut(self.query) = child;
        self.outer = parent.outer;
        self.ctes = Some(parent.ctes);
        parent.children
    }

    async fn bind<W: Work + Send>(
        mut self,
        routines: &dyn RoutineResolution,
        params: &[SQLParam],
        work: &mut W,
    ) -> Result<RowSchema, SQLError> {
        let mut children = self.enter(routines, params, work).await?;
        loop {
            if let Some((slot, outer)) = children.next(self.outer.as_ref()) {
                // Reserve before moving the child so every suspension can restore the original tree.
                self.parents.reserve(1)?;
                let child = mem::replace(slot.query_mut(self.query), empty_query());
                let parent = Parent {
                    query: mem::replace(self.query, child),
                    slot,
                    outer: mem::replace(&mut self.outer, outer),
                    ctes: self.ctes.take().expect("current query CTE scope"),
                    children,
                };
                self.parents.push(parent).expect("parent slot was reserved");
                children = self.enter(routines, params, work).await?;
            } else {
                let schema = {
                    let bound = mem::take(&mut children.outputs).install(self.scope);
                    bound
                        .scope
                        .bind_stored_root_expressions(
                            routines,
                            &mut self.query.root,
                            params,
                            self.outer.as_ref(),
                            work,
                        )
                        .await?
                };
                self.leave();
                let Some(parent) = self.parents.pop() else {
                    return Ok(schema);
                };
                let slot = parent.slot;
                let input = self.outer.take();
                children = self.restore(parent);
                if let QueryChildSlot::Subquery(_) = slot {
                    let query = slot.query_mut(self.query);
                    let output = self.scope.complete_query_output(routines, query, schema)?;
                    children
                        .outputs
                        .record(query, input.unwrap_or_default(), output)?;
                }
            }
        }
    }
}

impl Drop for Binding<'_> {
    fn drop(&mut self) {
        self.leave();
        while let Some(parent) = self.parents.pop() {
            self.restore(parent);
            self.leave();
        }
    }
}

pub(super) async fn bind<W: Work + Send>(
    scope: &mut SchemaScope,
    routines: &dyn RoutineResolution,
    query: &mut QueryPlan,
    params: &[SQLParam],
    outer: Option<&RowSchema>,
    work: &mut W,
) -> Result<RowSchema, SQLError> {
    let owner = scope.control().capture();
    let binding = Binding {
        parents: Stack::new(owner.control()),
        scope,
        query,
        outer: outer.cloned(),
        ctes: None,
    };
    let select = || binding.bind(routines, params, work);
    if W::MAY_SUSPEND {
        crate::construction::Read::with_constructor(owner.control(), select)?.await
    } else {
        crate::catalog::work::inline_with(select)
    }
}
