//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Expand the declared tuple descriptor without evaluating its source.

use super::super::{
    ownership::{AnalysisType, AnalysisVec},
    ExpressionType, LiteralInput, Preparation, QueryPlan, RowSchema, SQLError, ScalarExpr,
    SchemaContext,
};
use crate::{
    catalog::work::{ReferenceWork, Work},
    expr::composites::{descriptor_with_control, AnonymousFieldName},
    type_resolution::{base_type, field_selection},
    ColumnType,
};
use uqa_core::memory::{Produced, ProductionControl};

type Field = (Produced<String>, ExpressionType);

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(in crate::binding::preparation) async fn expand_list_item<W: Work + Send>(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<Option<AnalysisVec<Field>>, SQLError> {
        let Some(base) = field_selection::expansion_base(expression) else {
            return Ok(None);
        };
        let fields = self.expand_fields(base, input, subqueries, work).await?;
        self.parameters.retain_fields(expression, &fields)?;
        Ok(Some(fields))
    }

    pub(in crate::binding::preparation) async fn expand_fields<W: Work + Send>(
        &mut self,
        base: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<AnalysisVec<Field>, SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut fields = AnalysisVec::new(&control);
        let source = self
            .expression_with_work(base, input, subqueries, work)
            .await?;
        let mut work = ReferenceWork {
            control: &control,
            work,
        };
        let mut push = |name, ty: Option<&ColumnType>, collation, unknown| {
            let ty = ty.map(|ty| copy_type(ty, &control)).transpose()?;
            let field = super::field_result(ty, collation, unknown, std::slice::from_ref(&source));
            fields.push((name, field), &control)
        };
        if let Some(qualifier) = field_selection::composite_qualifier(base, input) {
            input.visit_qualified_star_positions(qualifier, &control, |name, _, _, ty| {
                push(
                    control.copy_text(name)?,
                    ty,
                    input.qualified_collation(qualifier, name).unwrap_or(0),
                    false,
                )
            })?;
        } else if let Some(ColumnType::Composite(reference)) = source.ty.as_deref().map(base_type) {
            let descriptor =
                descriptor_with_control(self.routines.composite_types(), reference.oid, &control)?;
            for attribute in &descriptor.attributes {
                work.checkpoint().await?;
                push(
                    control.copy_text(&attribute.name)?,
                    Some(&attribute.ty),
                    attribute.collation_oid(),
                    false,
                )?;
            }
        } else if let Some(descriptor) = &source.record_descriptor {
            for (position, field) in descriptor.fields.iter().enumerate() {
                work.checkpoint().await?;
                let name = match &descriptor.names {
                    Some(names) => control.copy_text(&names[position])?,
                    None => control.format(format_args!("{}", AnonymousFieldName(position)))?,
                };
                push(
                    name,
                    descriptor.types[position].as_ref(),
                    field.collation_oid,
                    field.sql_unknown,
                )?;
            }
        } else if matches!(
            source.ty.as_deref().map(base_type),
            Some(ColumnType::Record)
        ) {
            return Err(field_selection::unregistered_record());
        } else {
            let ty = source
                .ty
                .as_deref()
                .map_or_else(|| "unknown".into(), ColumnType::display_name);
            return Err(super::super::error(
                "42809",
                format!("type {ty} is not composite"),
            ));
        }
        Ok(fields)
    }
}

fn copy_type(ty: &ColumnType, control: &ProductionControl<'_>) -> Result<AnalysisType, SQLError> {
    AnalysisType::from_produced(ty.clone_with_control(control)?, control)
}
