//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Resolve visible target positions and expand wildcards once for physical ordering and cursor traversal.

use crate::{
    query::{OutputColumnMapping, PhysicalProjection},
    ProjectionTarget, RowSchema,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    ast::InternalRelationId,
    plan::ProjectionPlan,
    semantics::{
        projection_labels_with_control, visible_projection_source_position, ProjectionLabels,
    },
    SQLError, ScalarExpr,
};

pub(crate) struct Layout<'a> {
    pub(crate) projections: ProductionVec<'a, PhysicalProjection>,
    pub(crate) output: Produced<Vec<OutputColumnMapping>>,
}

#[derive(Clone, Copy)]
pub(crate) enum OutputSource<'a> {
    Logical(usize),
    Declared(&'a ScalarExpr),
    Qualified(&'a str, &'a str),
}

impl OutputSource<'_> {
    pub(crate) fn source_expression(
        self,
        schema: &RowSchema,
        control: &ProductionControl<'_>,
    ) -> Result<Produced<ScalarExpr>, SQLError> {
        Ok(match self {
            Self::Logical(position) => {
                let (name, memory) = control.copy_text(&schema.columns()[position])?.into_parts();
                control.finish(ScalarExpr::Column(name.into()), memory)?
            }
            Self::Qualified(qualifier, column) => {
                let (qualifier, qualifier_memory) = control.copy_text(qualifier)?.into_parts();
                let (column, column_memory) = control.copy_text(column)?.into_parts();
                control.finish(
                    ScalarExpr::qualified_column(qualifier, column),
                    control.combine(qualifier_memory, column_memory),
                )?
            }
            Self::Declared(expression) => expression.clone_with_control(control)?,
        })
    }
}

pub(crate) fn visit<'a>(
    declarations: &'a [ProjectionPlan],
    labels: &'a ProjectionLabels<'_>,
    schema: &'a RowSchema,
    control: &ProductionControl<'_>,
    mut observe: impl FnMut(&'a str, OutputSource<'a>) -> Result<(), SQLError>,
) -> Result<(), SQLError> {
    for (projection, label) in declarations.iter().zip(labels.iter()) {
        control.check()?;
        if matches!(projection.expr, ScalarExpr::Star) {
            for (position, column) in schema.columns().iter().enumerate() {
                control.check()?;
                if visible_projection_source_position(schema, position) {
                    observe(
                        schema.public_name(position).unwrap_or(column),
                        OutputSource::Logical(position),
                    )?;
                }
            }
            continue;
        }
        if let ScalarExpr::QualifiedStar(qualifier) = &projection.expr {
            schema.visit_qualified_star_positions(
                qualifier.as_str(),
                control,
                |column, logical, _, _| {
                    if let Some(position) = logical {
                        if visible_projection_source_position(schema, position) {
                            observe(column, OutputSource::Logical(position))?;
                        }
                    } else {
                        observe(column, OutputSource::Qualified(qualifier.as_str(), column))?;
                    }
                    Ok(())
                },
            )?;
            continue;
        }
        let position = match &projection.expr {
            ScalarExpr::Column(name) if label == name.as_str() => {
                schema.unqualified_position(name.as_str())
            }
            ScalarExpr::QualifiedColumn { qualifier, column } if label == column.as_str() => {
                schema.qualified_position(qualifier, column.as_str())
            }
            _ => None,
        };
        observe(
            label,
            position.map_or(
                OutputSource::Declared(&projection.expr),
                OutputSource::Logical,
            ),
        )?;
    }
    Ok(())
}

pub(crate) fn build<'a>(
    declarations: &[ProjectionPlan],
    schema: &RowSchema,
    collect_targets: bool,
    control: &ProductionControl<'a>,
) -> Result<Layout<'a>, SQLError> {
    let labels = projection_labels_with_control(declarations, &[], control)?;
    let mut projections = ProductionVec::new(*control);
    let mut output = ProductionVec::new(*control);
    let relation = InternalRelationId::allocate();
    let mut next_attribute = 0;
    visit(declarations, &labels, schema, control, |label, source| {
        output.reserve(1)?;
        // A label changes the output name, not the source slot or its ordering property.
        let position = match source {
            OutputSource::Logical(position) => Some(position),
            OutputSource::Declared(expression) => {
                crate::order_expression_position(schema, expression)
            }
            OutputSource::Qualified(..) => None,
        };
        let reference = if let Some(position) = position {
            ScalarExpr::Position(position)
        } else {
            let column = relation.column(next_attribute);
            next_attribute += 1;
            if collect_targets {
                projections.reserve(1)?;
                let (expression, memory) = source.source_expression(schema, control)?.into_parts();
                projections.push_produced(
                    control.finish((ProjectionTarget::Internal(column), expression), memory)?,
                )?;
            }
            ScalarExpr::InternalColumn(column)
        };
        let (label, memory) = control.copy_text(label)?.into_parts();
        output.push_produced(control.finish((label, reference), memory)?)?;
        Ok(())
    })?;
    Ok(Layout {
        projections,
        output: output.finish()?,
    })
}
