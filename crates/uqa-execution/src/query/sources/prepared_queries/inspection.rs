//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Inspect named inputs without constructing executable CTE declarations.

use super::{inputs, Inputs, Step};
use crate::query::scope::CTEScope;
use uqa_core::{
    memory::{ProductionControl, ProductionMap, ProductionVec},
    RelationIdentity, RelationName,
};
use uqa_sql::{
    catalog::{resolution::RelationLookupMode, view::StoredViewKind},
    plan::{QueryPlan, RelationalPlan, SourcePlan},
    SQLError,
};

pub(super) fn needed<S: Clone>(
    query: &QueryPlan,
    scope: &CTEScope<S>,
    control: ProductionControl<'_>,
) -> Result<bool, SQLError> {
    control.check()?;
    scope.relation_lookup_mode().ok_or_else(|| {
        SQLError::Internal("query execution scope has no statement name-resolution snapshot".into())
    })?;
    let needed = inspect_query(query, scope, ProductionVec::new(control), control)?;
    control.check()?;
    Ok(needed)
}

type Names<'q, 'c> = ProductionVec<'c, RelationName<'q>>;

fn fork<'q, 'c>(
    names: &Names<'q, 'c>,
    control: ProductionControl<'c>,
) -> Result<Names<'q, 'c>, SQLError> {
    let mut child = ProductionVec::new(control);
    child.extend_from_slice(names)?;
    Ok(child)
}

fn inspect_query<'q, 'c, S: Clone>(
    query: &'q QueryPlan,
    scope: &CTEScope<S>,
    names: Names<'q, 'c>,
    control: ProductionControl<'c>,
) -> Result<bool, SQLError> {
    inputs::walk(
        query,
        names,
        control,
        |query, mut names| {
            if !query.ctes.is_empty() {
                names.reserve(query.ctes.len())?;
                for cte in &query.ctes {
                    names.push_copy(RelationName::decoded(&cte.name))?;
                }
                names.as_mut_slice().sort_unstable();
                for cte in &query.ctes {
                    if let Some(body) = cte.body.query() {
                        if inspect_query(body, scope, fork(&names, control)?, control)? {
                            return Ok(Step::Stop);
                        }
                    }
                }
            }
            let (branches, slots, privilege_only) = match &query.root {
                RelationalPlan::QueryBlock(block) => {
                    if let Some(source) = &block.from {
                        if inspect_source(source, query.relations_bound, scope, &names, control)? {
                            return Ok(Step::Stop);
                        }
                    }
                    (
                        None,
                        &block.subqueries,
                        block.privilege_only_subquery_slots(control)?,
                    )
                }
                RelationalPlan::SetOp {
                    left,
                    right,
                    subqueries,
                    ..
                } => (
                    Some([left.as_ref(), right.as_ref()]),
                    subqueries,
                    ProductionMap::new(control),
                ),
                RelationalPlan::Values { subqueries, .. } => {
                    (None, subqueries, ProductionMap::new(control))
                }
            };
            Ok(Step::Descend(
                Inputs::new(branches, slots.iter(), privilege_only),
                names,
            ))
        },
        |names| fork(names, control),
    )
}

fn inspect_source<'q, 'c, S: Clone>(
    source: &'q SourcePlan,
    bound: bool,
    scope: &CTEScope<S>,
    names: &Names<'q, 'c>,
    control: ProductionControl<'c>,
) -> Result<bool, SQLError> {
    control.check()?;
    Ok(match source {
        SourcePlan::Table {
            name,
            executable_query: None,
            ..
        } => {
            if RelationIdentity::borrowed_reference(name)
                .filter(|reference| reference.schema.is_none())
                .is_some_and(|reference| names.binary_search(&reference.name).is_ok())
            {
                true
            } else if scope.is_visible_cte(name) {
                scope.deferred_reference(name).is_some()
            } else {
                let mut resolution = scope.relation_name_resolution()?;
                resolution.set_lookup_mode(if bound {
                    RelationLookupMode::Bound
                } else {
                    RelationLookupMode::Dynamic
                });
                scope
                    .catalog_read_view()?
                    .view_resolved(&resolution, name)?
                    .is_some_and(|view| view.kind == StoredViewKind::View)
            }
        }
        SourcePlan::Join { left, right, .. } => {
            inspect_source(left, bound, scope, names, control)?
                || inspect_source(right, bound, scope, names, control)?
        }
        SourcePlan::Subquery { body, .. } => {
            inspect_query(body, scope, fork(names, control)?, control)?
        }
        _ => false,
    })
}

#[cfg(test)]
mod tests;
