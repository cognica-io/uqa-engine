//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Substitute source-free scalar outputs and transfer the surviving join input to its query block.

use super::{
    transforms, Buffer, Context, JoinKind, MutableQueryPlan, OwnedScalarExpr, ProductionControl,
    RelationalPlan, RowSchema, SQLError, ScalarExpr, SourceChildSlot, SourcePlan,
};
use crate::empty_sources::result::{scalar_projection, ResultProjection};
use uqa_core::Value;
use uqa_sql::plan::AnalyzedSource;

mod projection;

struct Input<'a> {
    keep: SourceChildSlot,
    projection: ResultProjection<'a>,
    removed: &'a RowSchema,
    preceding: Option<&'a RowSchema>,
    outer: bool,
}

pub(super) fn rewrite(
    query: MutableQueryPlan,
    context: &Context<'_>,
    control: &ProductionControl<'_>,
) -> Result<MutableQueryPlan, SQLError> {
    let RelationalPlan::QueryBlock(block) = &query.root else {
        return Ok(query);
    };
    let (Some(mut source), Some(mut analyzed), Some(output)) = (
        block.from.as_ref(),
        query.analyzed_source.as_deref(),
        query.analyzed_output.as_ref(),
    ) else {
        return Ok(query);
    };
    if !matches!(source, SourcePlan::Join { .. })
        || !block.locking.is_empty()
        || block.has_projection_privileges()
        || !block.subqueries.is_empty()
        || analyzed.schema.columns_are_open(None)
    {
        return Ok(query);
    }
    let original = &analyzed.schema;
    let mut inputs = Buffer::new(*control);
    while let Some((input, survivor, schema)) = peel(source, analyzed, context, control)? {
        inputs.push(input)?;
        source = survivor;
        analyzed = schema;
    }
    if inputs.is_empty() {
        return Ok(query);
    }
    let (changed, expanded) = super::super::derived_projection::owned::expand_stars(
        query.copy_for_rewrite(control)?,
        Some(output),
        control,
    )?;
    if !expanded || super::projections(&changed).len() != output.len() {
        return Ok(query);
    }
    let (mut changed, qualified) = transforms::qualify(changed, original, control)?;
    if !qualified {
        return Ok(query);
    }
    for (position, label) in output.columns().iter().enumerate() {
        changed =
            changed.replace_projection_alias(position, Some(control.copy_text(label)?), control)?;
    }
    for input in inputs {
        let Some(next) = input.apply(changed, control)? else {
            return Ok(query);
        };
        changed = next;
    }
    query.commit_rewrite(changed.discard_source_analysis(control)?, control)
}

fn peel<'a>(
    source: &'a SourcePlan,
    analyzed: &'a AnalyzedSource,
    context: &Context<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<(Input<'a>, &'a SourcePlan, &'a AnalyzedSource)>, SQLError> {
    control.check()?;
    let SourcePlan::Join {
        left,
        right,
        kind,
        on,
        alias: None,
        column_aliases,
        using: None,
        natural: false,
        ..
    } = source
    else {
        return Ok(None);
    };
    let Some((left_schema, right_schema)) = analyzed.children.as_deref() else {
        return Ok(None);
    };
    if !column_aliases.is_empty() || matches!(kind, JoinKind::Full) {
        return Ok(None);
    }
    let outer = matches!(kind, JoinKind::Left | JoinKind::Right);
    if outer
        && !matches!(
            on,
            None | Some(
                ScalarExpr::Literal(Value::Bool(_) | Value::Null)
                    | ScalarExpr::TypedLiteral {
                        value: Value::Bool(_) | Value::Null,
                        ..
                    }
            )
        )
    {
        return Ok(None);
    }
    for (keep, candidate, removed, survivor, schema) in [
        (
            SourceChildSlot::Left,
            right,
            right_schema,
            left,
            left_schema,
        ),
        (
            SourceChildSlot::Right,
            left,
            left_schema,
            right,
            right_schema,
        ),
    ] {
        let keep_left = matches!(keep, SourceChildSlot::Left);
        if (outer && keep_left != matches!(kind, JoinKind::Left))
            || (!keep_left && reads_preceding(survivor))
        {
            continue;
        }
        let lateral = match &**candidate {
            SourcePlan::Values {
                internal_relation: None,
                lateral,
                ..
            } => *lateral,
            SourcePlan::Subquery {
                captured_output: None,
                body,
                lateral,
                ..
            } if body.relation_privilege_subject.is_none()
                && !matches!(&body.root, RelationalPlan::Values { subqueries, .. } if !subqueries.is_empty()) =>
            {
                *lateral
            }
            _ => continue,
        };
        let Some(projection) = ResultProjection::inspect(candidate, &|expr| {
            scalar_projection(expr, context.routines, context.volatility, control)
        })?
        else {
            continue;
        };
        if projection.width() != removed.schema.len()
            || matches!(projection, ResultProjection::Select(block)
            if block.r#where.is_some() || !block.subqueries.is_empty() || !block.privilege_subqueries.is_empty())
        {
            continue;
        }
        let input = Input {
            keep,
            projection,
            removed: &removed.schema,
            preceding: (lateral && keep_left).then_some(&schema.schema),
            outer,
        };
        return Ok(Some((input, survivor, schema)));
    }
    Ok(None)
}

/// A right-hand function or LATERAL input can depend on the row offered by its left sibling.
fn reads_preceding(source: &SourcePlan) -> bool {
    match source {
        SourcePlan::Function { .. } | SourcePlan::FunctionGroup { .. } => true,
        SourcePlan::Subquery { lateral, .. } | SourcePlan::Values { lateral, .. } => *lateral,
        SourcePlan::Join {
            lateral,
            left,
            right,
            ..
        } => *lateral || reads_preceding(left) || reads_preceding(right),
        SourcePlan::Table { .. } | SourcePlan::RetainedRows(_) => false,
    }
}
