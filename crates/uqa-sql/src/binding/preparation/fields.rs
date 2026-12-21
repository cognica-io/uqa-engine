//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Declared field results reuse the original argument analysis and the selected attribute metadata.

use crate::binding::preparation::{LiteralInput, SchemaContext};

use super::function_calls::ObservedFunctionArguments;
use super::{ColumnType, ExpressionType, Preparation, RowSchema, SQLError, ScalarExpr};
use crate::ast::{FunctionBinding, FunctionDispatch};
use crate::catalog::collations::derivation::Derivation;
use crate::schema::{RecordDescriptor, RecordFieldMetadata};
use crate::type_resolution::{base_type, field_selection};
use std::sync::Arc;

impl ExpressionType {
    /// Carry the selected function's OUT descriptor through a projection so that an enclosing query can resolve fields before reading a row.
    pub(super) fn bind_builtin_record_output(
        &mut self,
        name: &str,
        binding: Option<&FunctionBinding>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<(), SQLError> {
        if self.ty.as_deref() != Some(&ColumnType::Record) {
            return Ok(());
        }
        let Some(output) = crate::semantics::FixedRecordOutput::for_call(name, binding) else {
            return Ok(());
        };
        let metadata = output.metadata(control)?;
        self.record_fields = metadata.types;
        self.record_descriptor = metadata.descriptor;
        Ok(())
    }
}

pub(super) fn whole_row_descriptor(
    input: &RowSchema,
    qualifier: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Arc<RecordDescriptor>, SQLError> {
    use uqa_core::memory::ProductionVec;
    control.check()?;
    let mut names = ProductionVec::new(*control);
    let mut types = ProductionVec::new(*control);
    let mut fields = ProductionVec::new(*control);
    input.visit_qualified_star_positions(
        qualifier,
        control,
        |name, _, _, ty: Option<&ColumnType>| {
            names.push_produced(control.copy_text(name)?)?;
            let ty = if let Some(ty) = ty {
                let (ty, memory) = ty.clone_with_control(control)?.into_parts();
                control.finish(Some(ty), memory)?
            } else {
                control.finish(None, control.empty_reservation())?
            };
            types.push_produced(ty)?;
            fields.push_copy(RecordFieldMetadata {
                collation_oid: input.qualified_collation(qualifier, name).unwrap_or(0),
                sql_unknown: false,
            })?;
            Ok(())
        },
    )?;
    RecordDescriptor::from_parts_with_control(
        crate::schema::RecordFields::from_produced(types.finish()?, control)?,
        Some(names.finish()?),
        fields.finish()?,
        control,
    )
}

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) fn parameter_field(
        &self,
        expression: &ScalarExpr,
        value: ExpressionType,
    ) -> Result<ExpressionType, SQLError> {
        let ScalarExpr::QualifiedColumn { column, .. } = expression else {
            unreachable!("selected parameter attribute")
        };
        let control = self.scope.control();
        let (ty, collation) = field_selection::value_field_metadata_with_control(
            value.ty.as_deref(),
            column,
            Some(self.routines),
            &control,
        )?
        .ok_or_else(|| SQLError::Internal("missing parameter descriptor".into()))?;
        let ty = super::ownership::AnalysisType::from_produced(ty, &control)?;
        Ok(field_result(Some(ty), collation, false, &[value]))
    }

    pub(super) fn declared_field_selection(
        &self,
        binding: Option<&FunctionBinding>,
        args: &[ScalarExpr],
        arguments: &ObservedFunctionArguments,
        input: &RowSchema,
    ) -> Result<Option<ExpressionType>, SQLError> {
        let Some(binding) =
            binding.filter(|binding| binding.dispatch == Some(FunctionDispatch::FieldSelect))
        else {
            return Ok(None);
        };
        let [base, ScalarExpr::Literal(uqa_core::Value::Str(name))] = args else {
            return Err(SQLError::Internal(
                "field selection takes an expression and a field name".into(),
            ));
        };
        let mut sql_unknown = false;
        let control = self.scope.control();
        let copy_type =
            |ty: Option<&ColumnType>| -> Result<Option<super::ownership::AnalysisType>, SQLError> {
                ty.map(|ty| {
                    super::ownership::AnalysisType::from_produced(
                        ty.clone_with_control(&control)?,
                        &control,
                    )
                })
                .transpose()
            };
        let (ty, collation) =
            if let Some(qualifier) = field_selection::composite_qualifier(base, input) {
                if !input.has_qualified_column(qualifier, name) {
                    return Err(field_selection::missing_relation_column(qualifier, name));
                }
                (
                    copy_type(input.qualified_type(qualifier, name))?,
                    input.qualified_collation(qualifier, name).unwrap_or(0),
                )
            } else if let Some(field) = binding.composite_field() {
                (
                    copy_type(Some(&field.result_type))?,
                    field.collation_oid.unwrap_or_else(|| {
                        u32::try_from(crate::catalog::type_metadata::pg_type_collation_oid(
                            &field.result_type,
                        ))
                        .expect("field collation identity")
                    }),
                )
            } else {
                let Some(value) = arguments.values.first() else {
                    return Err(SQLError::Internal(
                        "field selection has no analyzed source".into(),
                    ));
                };
                if let Some(fields) = value.anonymous_constructor() {
                    let position = field_selection::anonymous_field_position(name, fields.len())
                        .ok_or_else(|| field_selection::undefined_record_field(name))?;
                    let field = &fields[position];
                    sql_unknown = field.is_sql_unknown();
                    (field.ty.clone(), field.initial_collation)
                } else if let Some(descriptor) = &value.record_descriptor {
                    let position = descriptor
                        .position(name)
                        .ok_or_else(|| field_selection::undefined_record_field(name))?;
                    sql_unknown = descriptor.fields[position].sql_unknown;
                    (
                        copy_type(descriptor.types[position].as_ref())?,
                        descriptor.fields[position].collation_oid,
                    )
                } else if matches!(value.ty.as_deref().map(base_type), Some(ColumnType::Record))
                    && value.record_origin != super::parameters::RecordOrigin::Expression
                {
                    return Err(field_selection::unregistered_record());
                } else if !matches!(
                    value.ty.as_deref().map(base_type),
                    Some(ColumnType::Composite(_) | ColumnType::Record)
                ) {
                    return Ok(None);
                } else if let Some((ty, collation)) =
                    field_selection::value_field_metadata_with_control(
                        value.ty.as_deref(),
                        name,
                        Some(self.routines),
                        &control,
                    )?
                {
                    (
                        Some(super::ownership::AnalysisType::from_produced(ty, &control)?),
                        collation,
                    )
                } else {
                    return Ok(None);
                }
            };
        let result = field_result(ty, collation, sql_unknown, &arguments.values);
        Ok(Some(result))
    }
}

fn field_result(
    ty: Option<super::ownership::AnalysisType>,
    collation: u32,
    sql_unknown: bool,
    inputs: &[ExpressionType],
) -> ExpressionType {
    let mut result = ExpressionType::independent_owned(ty, inputs);
    result.derivation = result
        .derivation
        .error_only()
        .combine(Derivation::implicit(i64::from(collation)));
    result.initial_collation = collation;
    if sql_unknown {
        result.mark_unknown_expression();
    }
    result
}

pub(super) mod expansion;

impl ExpressionType {
    pub(super) fn star(
        field: crate::semantics::ProjectionStarMetadata<'_>,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<Self, SQLError> {
        let field_type = field
            .ty
            .map(|ty| ty.clone_with_control(control))
            .transpose()?;
        let mut value = Self::resolved_produced(field_type, control)?;
        if let Some(oid) = field.collation {
            value.derivation = Derivation::column(oid, value.ty.as_deref());
            value.initial_collation = oid;
        }
        if let Some(record) = field.record {
            value.record_fields.clone_from(&record.types);
            value.record_descriptor.clone_from(&record.descriptor);
        }
        Ok(value)
    }
}
