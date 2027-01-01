//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Column projection, qualifier filters and row locks for a query block's physical FROM input.

use super::{CTEScope, QualifierFilters, SourceContext, SourcePlan};
use crate::query::binding::sources::{ensure_select_with_sources, SourceBindings};
use crate::{PhysicalOperator, RowSchema};
use uqa_sql::{plan::QueryBlockPlan, SQLError, SQLParam};

pub(in crate::query) enum BlockSourceAccess<'s, 'p> {
    /// A materialized block checks SELECT after resolving its locks. Its planner may have removed the input.
    Query {
        bindings: Option<&'s SourceBindings<'p>>,
        join_children: &'s [crate::query::measurement::JoinSlot],
        outer: Option<&'s RowSchema>,
        membership_only: bool,
    },
    /// Derived queries have checked SELECT before validating expressions.
    Authorized(Option<&'s SourceBindings<'p>>),
    /// A tuple-local recheck rebuilds scans with the locked rows pinned.
    LockRecheck,
}

pub(in crate::query) fn build_block_source<'a, S: Clone + Send + Sync + 'static>(
    context: &SourceContext<'a, S>,
    block: &QueryBlockPlan,
    from: &SourcePlan,
    params: &'a [SQLParam],
    ctes: &mut CTEScope<S>,
    schema: &RowSchema,
    access: BlockSourceAccess<'_, '_>,
) -> Result<(Box<dyn PhysicalOperator + 'a>, Option<QualifierFilters>), SQLError> {
    let mut columns = context
        .planning
        .column_prune(block, from, ctes, Some(schema))?;
    if matches!(
        access,
        BlockSourceAccess::Query {
            membership_only: true,
            ..
        }
    ) {
        if let Some(projections) = &mut columns {
            for source in projections.values_mut() {
                source.omit_retrieval_scores();
            }
        }
    }
    let filters = context.planning.qualifier_filters(block, from, ctes)?;
    let locks = crate::query::locking::resolve_row_locks(
        context.locking,
        from,
        &block.locking,
        block.r#where.as_ref(),
        params,
        ctes,
    )?;
    let checked;
    let bindings = match access {
        BlockSourceAccess::Query { bindings, .. } => {
            checked = ensure_select_with_sources(block, from, ctes, bindings)?;
            checked.as_ref()
        }
        BlockSourceAccess::Authorized(bindings) => bindings,
        BlockSourceAccess::LockRecheck => None,
    };
    let mut scope = ctes.enter_source_row_locks_with_control(
        locks,
        &context.ctes.production_resources()?.control(),
    )?;
    let operator = match access {
        BlockSourceAccess::Query { outer, .. } if context.planning.block_input_is_empty(block) => {
            super::empty_source_operator(context, from, params, &scope, outer)?
        }
        BlockSourceAccess::LockRecheck => super::build_join_operator_with_recheck_pins(
            context,
            from,
            params,
            &mut scope,
            columns.as_ref(),
            filters.as_ref(),
        )?,
        _ => super::build_join_operator_with_ctes_at_path(
            context,
            from,
            params,
            &mut scope,
            columns.as_ref(),
            filters.as_ref(),
            match access {
                BlockSourceAccess::Query { join_children, .. } if !join_children.is_empty() => {
                    super::source_operator::SourcePath::Explained {
                        slot: 0,
                        children: join_children,
                    }
                }
                _ => super::source_operator::SourcePath::Plain,
            },
            bindings,
        )?,
    };
    Ok((operator, filters))
}
