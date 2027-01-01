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

/// A positional reference needs the original input schema. A direct table
/// without aliases can resolve a named field from its physical declaration.
fn physical_field<'a>(
    expr: &'a ScalarExpr,
    schema: Option<&'a uqa_sql::RowSchema>,
    qualifier: &str,
    bound: bool,
) -> Option<&'a str> {
    if let Some(schema) = schema {
        let id = transforms::column_identity(expr, schema)?;
        return (id.qualifier() == Some(qualifier)).then(|| id.column());
    }
    if bound
        || matches!(expr,ScalarExpr::QualifiedColumn {qualifier:owner,..} if owner != qualifier)
    {
        return None;
    }
    uqa_sql::semantics::mutation_inputs::top_level_column(expr)
}

/// Remove only positive, top-level null tests on a single bound base relation.
/// A null-extended join input or a field of a composite needs its own test.
/// Track removed columns with the other permissions of the original query.
pub(in crate::optimizer) fn simplify_null_tests(
    query: MutableQueryPlan,
    statistics: &dyn SourceStatistics,
    work: &ProductionControl<'_>,
    storage: &ProductionControl<'_>,
) -> Result<MutableQueryPlan, SQLError> {
    let RelationalPlan::QueryBlock(block) = &query.root else {
        return Ok(query);
    };
    let (
        Some(predicate),
        Some(
            source @ SourcePlan::Table {
                name,
                column_aliases,
                bound_columns,
                include_descendants,
                executable_query: None,
                ..
            },
        ),
    ) = (&block.r#where, &block.from)
    else {
        return Ok(query);
    };
    if !column_aliases.is_empty() || !block.deferred_outer_rewrites.is_empty() {
        return Ok(query);
    }
    let Some(qualifier) = source.visible_qualifier() else {
        return Ok(query);
    };
    let schema = query.analyzed_source.as_ref().map(|input| &input.schema);
    if schema.is_some_and(|s| s.columns_are_open(Some(qualifier))) {
        return Ok(query);
    }
    let terms = match predicate {
        ScalarExpr::And(terms) => terms.as_slice(),
        other => std::slice::from_ref(other),
    };
    let mut columns = None;
    let mut removed = uqa_core::memory::ProductionVec::new(*work);
    for (slot, term) in terms.iter().enumerate() {
        work.check()?;
        let ScalarExpr::IsNull {
            expr,
            negated: true,
        } = term
        else {
            continue;
        };
        let Some(column) = physical_field(expr, schema, qualifier, bound_columns.is_some()) else {
            continue;
        };
        if columns.is_none() {
            let Some(heap) = statistics.heap_columns(name)? else {
                return Ok(query);
            };
            columns = Some(heap.columns);
        }
        let fields = columns.as_ref().unwrap();
        for (position, field) in fields.iter().enumerate() {
            work.check()?;
            if field.name == column {
                if field.proves_is_not_null(*include_descendants) {
                    removed.push_copy((slot, position))?;
                }
                break;
            }
        }
    }
    if removed.is_empty() {
        return Ok(query);
    }
    let len = terms.len();
    let qualifier = work.copy_text(qualifier)?;
    let fields = columns.unwrap();
    let (mut query, predicate) = query.take_where(storage)?;
    let mut predicate = predicate.unwrap();
    let mut keep = 0;
    let mut discarded = removed.iter().peekable();
    for slot in 0..len {
        work.check()?;
        if let Some(&(_, position)) = discarded.next_if(|&&(index, _)| index == slot) {
            let name = &fields[position].name;
            let id =
                uqa_sql::ColumnIdentity::from_parts_with_control(Some(&qualifier), name, storage)?;
            query = query.include_privilege_column(id, storage)?;
        } else {
            if keep != slot {
                predicate = predicate.swap_children(keep, slot, storage)?;
            }
            keep += 1;
        }
    }
    let predicate = match keep {
        0 => None,
        1 => Some(predicate.select_child(0)),
        n => Some(predicate.truncate_boolean_children(n, storage)?),
    };
    let query = query.replace_where(predicate, storage)?;
    let RelationalPlan::QueryBlock(block) = &query.root else {
        unreachable!()
    };
    let path = super::super::choose_access_path(block);
    query.set_access(path, storage)
}
