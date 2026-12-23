//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Projection labels, star expansion, and DML row-image schemas.

use super::DOC_ID_COLUMN;
use crate::ast::{Expr, ReturningAliases, SelectStmt};
use crate::plan::ProjectionPlan;
use crate::schema::columns::SystemAttribute;
use crate::{ColumnIdentity, RowSchema, SQLError, ScalarExpr};

mod labels;
mod mutation;
mod stars;
pub(crate) use labels::{field_selection_label, field_selection_name, rule_function_label};
pub use labels::{
    function_projection_label, projection_label_at, projection_labels_with_control,
    visit_query_output_columns, with_projection_label, ProjectionLabels,
};
pub use mutation::{mutation_clause_schema_with_control, returning_expression_schema_with_control};
pub use stars::{
    bound_projection_expression_with_control, visit_bound_projection_star_fields,
    ProjectionFieldVisitor,
};
pub(crate) use stars::{
    row_star_fields_with_control, star_field_expression, visit_bound_projection_star_metadata_from,
};
pub use stars::{visit_bound_projection_star_metadata, ProjectionStarMetadata};

/// Label for a target without an explicit or derived name.
pub const UNNAMED_COLUMN: &str = "?column?";

pub fn projection_columns(projections: &[ProjectionPlan]) -> Vec<String> {
    projections.iter().map(projection_label_at).collect()
}

/// Find the subquery supplying a written target's name before lowering.
/// The caller derives the label in the namespace that expanded its stars.
pub(crate) fn target_query(mut expr: &Expr) -> Option<&SelectStmt> {
    loop {
        expr = match expr {
            Expr::ScalarSubquery(query) => return Some(query),
            Expr::Cast { expr, .. } => expr,
            Expr::Case {
                else_branch: Some(value),
                ..
            } => value,
            Expr::Func {
                binding: Some(binding),
                args,
                ..
            } if binding
                .dispatch
                .is_some_and(crate::ast::FunctionDispatch::inherits_operand_name) =>
            {
                args.first()?
            }
            _ => return None,
        };
    }
}

/// A scalar subquery takes its value from exactly one visible output after star expansion.
pub(crate) fn scalar_subquery_target<T>(outputs: &[T]) -> Result<&T, SQLError> {
    match outputs {
        [output] => Ok(output),
        _ => Err(SQLError::Parse(
            "subquery must return only one column".into(),
        )),
    }
}

/// Resolve a direct output name or ordinal against the visible select list.
pub fn direct_output_position<'s>(
    expression: &ScalarExpr,
    labels: impl ExactSizeIterator<Item = &'s str>,
    clause: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<usize>, SQLError> {
    control.check()?;
    match expression {
        ScalarExpr::Literal(uqa_core::Value::Int(position)) => {
            query_output_position(*position, labels.len(), clause).map(Some)
        }
        ScalarExpr::Column(name) => {
            let mut found = None;
            for (position, label) in labels.enumerate() {
                control.check()?;
                if label == name.as_str() && found.replace(position).is_some() {
                    return Err(SQLError::AmbiguousColumn(name.to_string()));
                }
            }
            Ok(found)
        }
        _ => Ok(None),
    }
}

/// Resolve an SQL92 output ordinal against the expanded SELECT list before using its type or physical expression.
pub fn query_output_position(position: i64, width: usize, clause: &str) -> Result<usize, SQLError> {
    usize::try_from(position)
        .ok()
        .and_then(|position| position.checked_sub(1))
        .filter(|position| *position < width)
        .ok_or_else(|| output_position_error(clause, position))
}

pub fn output_position_error(clause: &str, position: i64) -> SQLError {
    SQLError::Routine {
        sqlstate: "42P10".into(),
        message: format!("{clause} position {position} is not in select list"),
    }
}

pub fn expand_from_star_columns(
    columns: Vec<String>,
    projections: &[ProjectionPlan],
    source_schema: &RowSchema,
) -> Result<Vec<String>, SQLError> {
    let mut output = Vec::new();
    for (position, projection) in projections.iter().enumerate() {
        match &projection.expr {
            ScalarExpr::Star => {
                output.extend(
                    source_schema
                        .columns()
                        .iter()
                        .enumerate()
                        .filter(|(position, _)| {
                            visible_projection_source_position(source_schema, *position)
                        })
                        .map(|(source_position, column)| {
                            source_schema
                                .public_name(source_position)
                                .unwrap_or(column)
                                .to_string()
                        }),
                );
            }
            ScalarExpr::QualifiedStar(qualifier) => {
                source_schema.resolve_star_namespace(qualifier)?;
                let qualified_columns = source_schema
                    .qualified_star_position_layout(qualifier)
                    .into_iter()
                    .filter(|(_, logical, _, _)| {
                        logical.is_none_or(|position| {
                            visible_projection_source_position(source_schema, position)
                        })
                    })
                    .map(|(column, _, _, _)| column)
                    .collect::<Vec<_>>();
                if qualified_columns.is_empty() && !source_schema.has_qualifier(qualifier) {
                    return Err(source_schema.unknown_qualifier(qualifier, None));
                }
                output.extend(qualified_columns);
            }
            _ => output.push(columns[position].clone()),
        }
    }
    Ok(output)
}

pub fn bound_projection_expression(schema: &RowSchema, position: usize) -> ScalarExpr {
    let control = uqa_core::memory::ProductionControl::uncontrolled();
    bound_projection_expression_with_control(schema, position, &control)
        .expect("ordinary projection reference")
        .finish(&control)
        .expect("ordinary reference completion")
        .into_uncontrolled()
        .expect("ordinary reference ownership")
}

pub fn expand_bound_projection_stars(
    projections: &[ProjectionPlan],
    schema: &RowSchema,
) -> Result<Vec<ProjectionPlan>, SQLError> {
    expand_bound_projection_stars_in_scope(projections, schema, schema)
}

/// Bare stars expand the local FROM output, while qualified stars can select an admitted enclosing namespace.
pub fn expand_bound_projection_stars_in_scope(
    projections: &[ProjectionPlan],
    schema: &RowSchema,
    expression_schema: &RowSchema,
) -> Result<Vec<ProjectionPlan>, SQLError> {
    Ok(expand_bound_projection_stars_with_control(
        projections,
        schema,
        expression_schema,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?
    .into_uncontrolled()
    .expect("ordinary wildcard projection"))
}

/// Expand wildcards into independently admitted bound fields and keep the other target declarations in their original order.
pub fn expand_bound_projection_stars_with_control(
    projections: &[ProjectionPlan],
    schema: &RowSchema,
    expression_schema: &RowSchema,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<Vec<ProjectionPlan>>, SQLError> {
    let mut expanded = uqa_core::memory::ProductionVec::new(*control);
    for projection in projections {
        control.check()?;
        let star = visit_bound_projection_star_fields(
            &projection.expr,
            schema,
            expression_schema,
            control,
            &mut |column, position, qualifier| {
                let selected = if qualifier.is_some() {
                    expression_schema
                } else {
                    schema
                };
                expanded.reserve(1)?;
                let field = crate::plan::OwnedProjection {
                    expression: stars::star_field_expression(
                        selected, column, position, qualifier, control,
                    )?,
                    alias: Some(control.copy_text(column)?),
                };
                expanded.push_produced(field.finish(control)?)?;
                Ok(())
            },
        )?;
        if !star {
            expanded.reserve(1)?;
            expanded.push_produced(projection.clone_with_control(control)?)?;
        }
    }
    Ok(expanded.finish()?)
}

pub fn visible_projection_source_position(schema: &RowSchema, position: usize) -> bool {
    schema.wildcard_position_visible(position)
}

pub fn returning_context_schema(
    columns: &[String],
    types: &[Option<crate::ast::ColumnType>],
    composite_width: usize,
    target_qualifier: &str,
    aliases: &ReturningAliases,
) -> RowSchema {
    let target =
        RowSchema::with_qualified_types(target_qualifier, columns.to_vec(), types.to_vec());
    returning_schema_for_target(target, composite_width, aliases)
}

/// Add OLD/NEW image bindings to an already-qualified, positional target schema. Each image retains the target column's selected collation even when the image's value is NULL.
pub fn returning_schema_for_target(
    target: RowSchema,
    composite_width: usize,
    aliases: &ReturningAliases,
) -> RowSchema {
    let width = target.len();
    assert_eq!(
        target.physical_width(),
        width,
        "RETURNING target must be positional"
    );
    assert!(
        composite_width <= width,
        "RETURNING user columns must belong to the target"
    );
    debug_assert!((0..width).all(|position| target.slot(position) == Some(position)));
    let target = RowSchema::with_wildcard_hidden_positions(&target, composite_width..width);
    let types = target.column_types();
    let hidden_types = types
        .iter()
        .cloned()
        .chain(types.iter().cloned())
        .collect::<Vec<_>>();
    let schema = RowSchema::append_hidden_typed(&target, &hidden_types);
    let identity_aliases = target
        .columns()
        .iter()
        .enumerate()
        .flat_map(|(position, column)| {
            [
                (
                    ColumnIdentity::qualified(&aliases.old, column),
                    width + position,
                    types[position].clone(),
                ),
                (
                    ColumnIdentity::qualified(&aliases.new, column),
                    width * 2 + position,
                    types[position].clone(),
                ),
            ]
        })
        .collect::<Vec<_>>();
    let mut schema = RowSchema::with_physical_identity_aliases(&schema, &identity_aliases);
    for (binding, oid) in target.collation_overrides() {
        let crate::schema::CollationBinding::Column(position) = binding else {
            continue;
        };
        for qualifier in [&aliases.old, &aliases.new] {
            let identity = ColumnIdentity::qualified(qualifier, &target.columns()[position]);
            schema = schema
                .with_collation_override(crate::schema::CollationBinding::Alias(&identity), oid)
                .expect("RETURNING image alias retains its target's type");
        }
    }
    schema
}

pub fn returning_expression_schema(
    target: &RowSchema,
    target_qualifier: &str,
    aliases: &ReturningAliases,
    supplemental: Option<&RowSchema>,
) -> RowSchema {
    let composite_width = target.len();
    let (columns, types) = target_with_system_columns(target);
    let width = columns.len();
    let schema = RowSchema::with_qualified_types(target_qualifier, columns, types)
        .with_column_collations((0..width).map(|position| target.column_collation(position)))
        .with_target_range(target);
    let target = returning_schema_for_target(schema, composite_width, aliases);
    supplemental.map_or(target.clone(), |source| {
        RowSchema::join(&target, source, std::iter::empty())
    })
}

/// The row scope of the clauses of a data-modifying statement other than `RETURNING`: the target, named by its name or alias, with its system columns, and the statement's other sources. The `old` and `new` aliases of the target belong to `RETURNING` alone.
#[must_use]
pub fn mutation_clause_schema(
    target: &RowSchema,
    target_qualifier: &str,
    supplemental: Option<&RowSchema>,
) -> RowSchema {
    let composite_width = target.len();
    let (columns, types) = target_with_system_columns(target);
    let width = columns.len();
    let target = RowSchema::with_wildcard_hidden_positions(
        &RowSchema::with_qualified_types(target_qualifier, columns, types)
            .with_column_collations((0..width).map(|position| target.column_collation(position))),
        composite_width..width,
    )
    .with_target_range(target);
    supplemental.map_or(target.clone(), |source| {
        RowSchema::join(&target, source, std::iter::empty())
    })
}

/// The target's columns followed by the system columns a statement can name on it.
pub fn target_with_system_columns(
    target: &RowSchema,
) -> (Vec<String>, Vec<Option<crate::ast::ColumnType>>) {
    let mut columns = target.columns().to_vec();
    let mut types = target.column_types().to_vec();
    append_mutation_metadata(&mut columns, &mut types);
    (columns, types)
}

pub fn append_mutation_metadata(
    columns: &mut Vec<String>,
    types: &mut Vec<Option<crate::ColumnType>>,
) {
    for (name, ty) in mutation_metadata_columns(columns) {
        columns.push(name.into());
        types.push(Some(ty.clone()));
    }
}

pub(super) fn mutation_metadata_columns(
    columns: &[String],
) -> impl Iterator<Item = (&'static str, &'static crate::ColumnType)> {
    (!columns.iter().any(|column| column == DOC_ID_COLUMN))
        .then_some((DOC_ID_COLUMN, const { &crate::ColumnType::BigInteger }))
        .into_iter()
        .chain(
            SystemAttribute::ROW_ATTRIBUTES
                .map(|attribute| (attribute.name(), attribute.column_type())),
        )
}

/// Observe declared output width without constructing or copying public labels.
pub fn query_plan_output_width_with_control(
    mut plan: &crate::plan::QueryPlan,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<usize>, SQLError> {
    loop {
        control.check()?;
        match &plan.root {
            crate::plan::RelationalPlan::QueryBlock(block) => {
                return Ok(Some(block.projections.len()))
            }
            crate::plan::RelationalPlan::SetOp { left, .. } => plan = left,
            crate::plan::RelationalPlan::Values { rows, .. } => {
                return Ok(rows.first().map(Vec::len))
            }
        }
    }
}

pub fn query_plan_output_columns(plan: &crate::plan::QueryPlan) -> Option<Vec<String>> {
    match &plan.root {
        crate::plan::RelationalPlan::QueryBlock(block) => {
            Some(projection_columns(&block.projections))
        }
        crate::plan::RelationalPlan::SetOp { left, .. } => query_plan_output_columns(left),
        crate::plan::RelationalPlan::Values { rows, .. } => rows.first().map(|row| {
            (1..=row.len())
                .map(|index| format!("column{index}"))
                .collect()
        }),
    }
}

pub fn should_defer_distinct_limit(stmt: &crate::plan::QueryBlockPlan) -> bool {
    stmt.distinct && (stmt.limit.is_some() || stmt.offset.is_some())
}

pub fn select_execution_stmt(
    stmt: &crate::plan::QueryBlockPlan,
    defer_distinct_limit: bool,
) -> crate::plan::QueryBlockPlan {
    if !defer_distinct_limit {
        return stmt.clone();
    }
    let mut exec_stmt = stmt.clone();
    exec_stmt.limit = None;
    exec_stmt.offset = None;
    exec_stmt
}

pub fn query_plan_output_columns_with_control(
    plan: &crate::plan::QueryPlan,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Option<uqa_core::memory::Produced<Vec<String>>>, SQLError> {
    let mut names = uqa_core::memory::ProductionVec::new(*control);
    if !visit_query_output_columns(plan, &[], control, &mut |name| {
        names.push_produced(control.copy_text(name)?)?;
        Ok(())
    })? {
        return Ok(None);
    }
    Ok(Some(names.finish()?))
}
