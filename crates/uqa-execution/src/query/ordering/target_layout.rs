//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Assign internal output identities and retain only the targets needed by the requested construction.

use crate::{
    query::{OutputColumnMapping, PhysicalProjection},
    ProjectionTarget, RowSchema,
};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use uqa_sql::{
    ast::InternalRelationId,
    plan::ProjectionPlan,
    semantics::{projection_labels_with_control, visible_projection_source_position},
    SQLError, ScalarExpr,
};

pub(crate) struct Layout<'a> {
    pub(crate) projections: ProductionVec<'a, PhysicalProjection>,
    pub(crate) output: Produced<Vec<OutputColumnMapping>>,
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
    let mut record = |label: &str, source| -> Result<(), SQLError> {
        output.reserve(1)?;
        let (label, memory) = control.copy_text(label)?.into_parts();
        output.push_produced(control.finish((label, source), memory)?)?;
        Ok(())
    };
    for (projection, label) in declarations.iter().zip(labels.iter()) {
        control.check()?;
        if matches!(projection.expr, ScalarExpr::Star) {
            for (position, column) in schema.columns().iter().enumerate() {
                control.check()?;
                if visible_projection_source_position(schema, position) {
                    record(
                        schema.public_name(position).unwrap_or(column),
                        ScalarExpr::Position(position),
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
                            record(column, ScalarExpr::Position(position))?;
                        }
                    } else {
                        let internal = relation.column(next_attribute);
                        next_attribute += 1;
                        if collect_targets {
                            projections.reserve(1)?;
                            let (qualifier, qualifier_memory) =
                                control.copy_text(qualifier.as_str())?.into_parts();
                            let (name, name_memory) = control.copy_text(column)?.into_parts();
                            projections.push_produced(control.finish(
                                (
                                    ProjectionTarget::Internal(internal),
                                    ScalarExpr::qualified_column(qualifier, name),
                                ),
                                control.combine(qualifier_memory, name_memory),
                            )?)?;
                        }
                        record(column, ScalarExpr::InternalColumn(internal))?;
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
        if let Some(position) = position {
            record(label, ScalarExpr::Position(position))?;
        } else {
            let internal = relation.column(next_attribute);
            next_attribute += 1;
            if collect_targets {
                projections.reserve(1)?;
                let (expression, memory) =
                    projection.expr.clone_with_control(control)?.into_parts();
                projections.push_produced(
                    control.finish((ProjectionTarget::Internal(internal), expression), memory)?,
                )?;
            }
            record(label, ScalarExpr::InternalColumn(internal))?;
        }
    }
    Ok(Layout {
        projections,
        output: output.finish()?,
    })
}
