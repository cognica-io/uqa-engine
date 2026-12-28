//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Dependencies of FROM inputs before their output namespace becomes visible.

use super::memory::{Analysis, CTEs};
use super::{
    enclosing_scope, references_outer, CorrelationContext, QueryPlan, SQLError, SourcePlan, Task,
};
use crate::production::Buffer;
use uqa_core::memory::ProductionControl;

/// Whether a FROM item needs the calling join's current row. An explicit LATERAL marker permits references but does not itself require per-row execution. Enclosing-query identities in `input` remain constant during this join.
pub fn source_depends_on_current_row(
    context: CorrelationContext<'_>,
    source: &SourcePlan,
    subqueries: &[QueryPlan],
    input: &crate::RowSchema,
) -> Result<bool, SQLError> {
    source_depends_on_current_row_with_control(
        context,
        source,
        subqueries,
        input,
        &ProductionControl::uncontrolled(),
    )
}

/// Analyze the join input under the caller's production controls.
pub fn source_depends_on_current_row_with_control(
    context: CorrelationContext<'_>,
    source: &SourcePlan,
    subqueries: &[QueryPlan],
    input: &crate::RowSchema,
    control: &ProductionControl<'_>,
) -> Result<bool, SQLError> {
    control.check()?;
    let mut scopes = Buffer::new(control);
    scopes.push(enclosing_scope(input, control)?, control)?;
    references_outer(
        Analysis {
            context,
            control: *control,
        },
        Task::Source(source, subqueries, false),
        &mut scopes,
        CTEs::new(),
    )
}
