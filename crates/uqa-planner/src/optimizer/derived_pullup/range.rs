//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind range aliases and ordered wildcard projections against their original input schema.

use super::{
    named_projection, transforms, MutableQueryPlan, OwnedScalarExpr, ProductionControl,
    RelationalPlan, SQLError, ScalarExpr, SourcePlan,
};
use crate::SourceStatistics;
use uqa_sql::semantics::{bound_source_fields_with_control, range_alias_field};

pub(in crate::optimizer) fn has_range_projection(query: &MutableQueryPlan) -> bool {
    let RelationalPlan::QueryBlock(block) = &query.root else {
        return false;
    };
    let Some(SourcePlan::Table {
        column_aliases,
        executable_query: None,
        ..
    }) = &block.from
    else {
        return false;
    };
    let ordered_star = !block.order_by.is_empty()
        && block
            .projections
            .iter()
            .any(|item| matches!(item.expr, ScalarExpr::Star | ScalarExpr::QualifiedStar(_)));
    (ordered_star || !column_aliases.is_empty())
        && block.subqueries.is_empty()
        && block.deferred_outer_rewrites.is_empty()
        && !block.has_projection_privileges()
}

/// Both positional range aliases and ORDER BY ordinals refer to the expanded
/// projection. Bind them while the analyzed names and positions are available.
/// The general source operator owns correlated ranges and open document schemas.
pub(in crate::optimizer) fn bind_table_attributes(
    query: MutableQueryPlan,
    statistics: &dyn SourceStatistics,
    control: &ProductionControl<'_>,
) -> Result<MutableQueryPlan, SQLError> {
    let RelationalPlan::QueryBlock(block) = &query.root else {
        return Ok(query);
    };
    let Some(
        source @ SourcePlan::Table {
            name,
            column_aliases,
            bound_columns,
            executable_query: None,
            ..
        },
    ) = &block.from
    else {
        return Ok(query);
    };
    if !has_range_projection(&query) {
        return Ok(query);
    }
    let (Some(input), Some(output)) = (&query.analyzed_source, &query.analyzed_output) else {
        return Ok(query);
    };
    let Some(qualifier) = source.visible_qualifier() else {
        return Ok(query);
    };
    if input.schema.columns_are_open(Some(qualifier)) {
        return Ok(query);
    }
    let Some(heap) = statistics.heap_columns(name)? else {
        return Ok(query);
    };
    let Some(changed) = named_projection(&query, &input.schema, output, control)? else {
        return Ok(query);
    };
    if column_aliases.is_empty() {
        return query.commit_rewrite(changed.discard_source_analysis(control)?, control);
    }
    let fields = bound_source_fields_with_control(
        heap.columns.iter().map(|column| column.name.as_str()),
        bound_columns.as_deref(),
        Some(column_aliases.len()),
        control,
    )?;
    if fields.len() != column_aliases.len() {
        return Ok(query);
    }
    let changed = transforms::local(changed, control, &mut |expression| {
        expression.replace_nodes(control, &mut |node| {
            let ScalarExpr::QualifiedColumn {
                qualifier: owner,
                column,
            } = node
            else {
                return Ok(None);
            };
            if owner != qualifier {
                return Ok(None);
            }
            let Some(field) = range_alias_field(column, column_aliases, &fields) else {
                return Ok(None);
            };
            Ok(Some(OwnedScalarExpr::positioned_column(
                control.copy_text(field)?,
                Some(control.copy_text(owner)?),
                column.position(),
                control,
            )?))
        })
    })?;
    drop(fields);
    query.commit_rewrite(changed.bind_scan_projection(control)?, control)
}
