//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve outer slots only after the nearer FROM entries are known.
//! A range name shadows unqualified relation references. Only an unaliased
//! entry of the same relation shadows a schema-qualified reference.

use super::{scalar, scalars, Range, Resolve};
use crate::plan::{
    CTEPlan, CTEPlanBody, MutableQueryPlan, MutableSourcePlan, QueryChildSlot, RelationalPlan,
    SourceChildSlot, SourcePlan,
};
use crate::{
    plan::{OwnedScalarExpr, ScalarQueryArena},
    semantics::SubquerySlots,
    SQLError,
};
use uqa_core::memory::{ProductionControl, ProductionSmallVec};

#[derive(Clone, Copy)]
pub(super) struct Shadow {
    pub(super) ordinal: usize,
    pub(super) qualified: bool,
}

type Hidden<'a> = ProductionSmallVec<'a, [Shadow; 4]>;

/// Visit a source scalar and its subqueries before a join alias replaces
/// the input namespace or a following FROM item becomes visible.
pub(super) struct SourceQueries<'a, 'b> {
    pub(super) arena: &'a mut ScalarQueryArena,
    pub(super) visited: &'a mut SubquerySlots<'b>,
}

impl SourceQueries<'_, '_> {
    pub(super) fn bind(
        &mut self,
        binding: &mut Binding<'_, '_, '_>,
        expr: OwnedScalarExpr,
        hidden: &[Shadow],
    ) -> Result<OwnedScalarExpr, SQLError> {
        let control = binding.control;
        self.visited.observe(&expr, &control, |slot| {
            self.arena
                .map_query(slot, &control, |query| binding.query(query, hidden))
        })?;
        scalar(expr, binding.entries, hidden, &control)
    }
}

pub(super) struct Binding<'a, 'b, 'c> {
    pub(super) entries: &'a [Range],
    pub(super) resolve: &'a mut Resolve<'b>,
    pub(super) control: ProductionControl<'c>,
}

impl Binding<'_, '_, '_> {
    pub(super) fn expressions(
        &mut self,
        mut input: MutableQueryPlan,
        hidden: &[Shadow],
        visited: &SubquerySlots<'_>,
    ) -> Result<MutableQueryPlan, SQLError> {
        let control = self.control;
        input = scalars::query(input, scalars::Order::Rename, &control, &mut |expr| {
            scalar(expr, self.entries, hidden, &control)
        })?;
        for index in 0..scalars::query_count(&input) {
            if !visited.contains(index) {
                input =
                    input.map_query_child(QueryChildSlot::Subquery(index), &control, |query| {
                        self.query(query, hidden)
                    })?;
            }
        }
        Ok(input)
    }

    pub(super) fn query(
        &mut self,
        mut input: MutableQueryPlan,
        outer: &[Shadow],
    ) -> Result<MutableQueryPlan, SQLError> {
        let control = self.control;
        control.check()?;
        for index in 0..input.ctes.len() {
            if matches!(input.ctes[index].body, CTEPlanBody::Query(_)) {
                input = input.map_query_child(QueryChildSlot::CTE(index), &control, |query| {
                    self.query(query, outer)
                })?;
            }
        }
        let mut hidden = Hidden::new(control);
        for &mask in outer {
            hidden.push(mask)?;
        }
        let mut visited = SubquerySlots::new(scalars::query_count(&input), control)?;
        match &input.root {
            RelationalPlan::QueryBlock(_) => {
                input =
                    input.map_source_with_parent_and_arena(&control, |parent, source, arena| {
                        self.source(
                            source,
                            &parent.ctes,
                            &mut hidden,
                            outer.len(),
                            &mut SourceQueries {
                                arena,
                                visited: &mut visited,
                            },
                        )
                    })?;
            }
            RelationalPlan::SetOp { .. } => {
                for child in [QueryChildSlot::Left, QueryChildSlot::Right] {
                    input =
                        input.map_query_child(child, &control, |query| self.query(query, outer))?;
                }
            }
            RelationalPlan::Values { .. } => {}
        }
        self.expressions(input, &hidden, &visited)
    }

    fn source(
        &mut self,
        mut source: MutableSourcePlan,
        ctes: &[CTEPlan],
        hidden: &mut Hidden<'_>,
        inherited: usize,
        scopes: &mut SourceQueries<'_, '_>,
    ) -> Result<MutableSourcePlan, SQLError> {
        let control = self.control;
        control.check()?;
        match &*source {
            SourcePlan::Join { alias, .. } => {
                let aliased = alias.is_some();
                let start = hidden.len();
                for slot in [SourceChildSlot::Left, SourceChildSlot::Right] {
                    source = source.map_child(slot, &control, |child| {
                        self.source(child, ctes, hidden, inherited, scopes)
                    })?;
                }
                // ON sees the inputs of this join and the enclosing query
                // levels. A preceding peer is visible only to lateral inputs.
                let mut on = Hidden::new(control);
                for &mask in hidden[..inherited].iter().chain(&hidden[start..]) {
                    on.push(mask)?;
                }
                source = scalars::source_node(source, &control, &mut |expr| {
                    scopes.bind(self, expr, &on)
                })?;
                if !aliased {
                    return Ok(source);
                }
                while hidden.len() > start {
                    hidden.pop();
                }
            }
            SourcePlan::Subquery { lateral, .. } => {
                let visible = if *lateral {
                    &hidden[..]
                } else {
                    &hidden[..inherited]
                };
                source = source.map_query(&control, |query| self.query(query, visible))?;
            }
            _ => {
                source = scalars::source_node(source, &control, &mut |expr| {
                    scopes.bind(self, expr, hidden)
                })?;
            }
        }
        if let Some(qualifier) = source.visible_qualifier() {
            if self
                .entries
                .iter()
                .any(|entry| entry.relation.name == qualifier)
            {
                let relation = match &*source {
                    SourcePlan::Table {
                        alias: None, name, ..
                    } if !ctes.iter().any(|cte| cte.name == *name) => (self.resolve)(&source)?,
                    _ => None,
                };
                for entry in self
                    .entries
                    .iter()
                    .filter(|entry| entry.relation.name == qualifier)
                {
                    let qualified = relation
                        .as_ref()
                        .is_some_and(|ty| ty.relation_oid == entry.relation.relation_oid);
                    hidden.push(Shadow {
                        ordinal: entry.ordinal,
                        qualified,
                    })?;
                }
            }
        }
        Ok(source)
    }
}
