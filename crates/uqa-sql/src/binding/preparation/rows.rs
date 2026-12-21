//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Coerce already analyzed ROW inputs without observing their expressions a second time.

use crate::binding::preparation::{LiteralInput, SchemaContext};

use super::ownership::AnalysisVec;
use super::{ColumnType, ExpressionType, Preparation, SQLError};
use crate::ast::CastContext;
use crate::expr::composites::DROPPED_ROW_FIELD_TYPE;
use crate::type_resolution::composite_rows::{row_cast_error, validate_width};

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) fn comparison_selection(
        &mut self,
        op: crate::type_resolution::BinaryOperatorInput<'_>,
        left: &mut ExpressionType,
        right: &mut ExpressionType,
    ) -> Result<
        (
            [super::ownership::AnalysisType; 2],
            Option<uqa_core::memory::Produced<crate::ast::FunctionBinding>>,
        ),
        SQLError,
    > {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let selection = op.signature(
            left.ty.as_deref(),
            right.ty.as_deref(),
            Some(self.routines),
            &control,
        )?;
        let binding = selection.declared_binding(self.routines, &control)?;
        if let Some(binding) = &binding {
            self.scope.record_routine_dependency(binding)?;
        }
        let [left, right, result] = self.apply_binary_types(left, right, &selection.types)?;
        crate::type_resolution::row_comparison::require_boolean(&result)?;
        Ok(([left, right], binding))
    }

    pub(super) fn retain_operator_subquery_test(
        &mut self,
        target: &crate::ScalarExpr,
        binding: uqa_core::memory::Produced<crate::ast::FunctionBinding>,
    ) -> Result<(), SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let (binding, memory) = binding.into_parts();
        let operator = binding
            .operator_oid()
            .expect("selected subquery operator")
            .get();
        self.parameters.retain_subquery_test(
            target,
            control.finish(
                crate::ir::BoundSubqueryTest::Function { operator, binding },
                memory,
            )?,
        )
    }

    pub(super) fn retain_scalar_subquery_test(
        &mut self,
        target: &crate::ScalarExpr,
        op: crate::type_resolution::BinaryOperatorInput<'_>,
        types: [&ColumnType; 2],
        derivation: crate::catalog::collations::derivation::Derivation,
    ) -> Result<(), SQLError> {
        let control = self.scope.control();
        let collation = derivation.input_selection(
            types
                .into_iter()
                .any(crate::schema::composites::type_is_collatable),
        )?;
        let test = op.bind_scalar_test(types, collation, &control)?;
        self.parameters.retain_subquery_test(target, test)
    }

    pub(super) fn coerce_row_comparison(
        &mut self,
        op: crate::type_resolution::BinaryOperatorInput<'_>,
        left: &mut ExpressionType,
        right: &mut ExpressionType,
        distinct: bool,
        target: Option<&crate::ScalarExpr>,
    ) -> Result<(), SQLError> {
        let (Some(left), Some(right)) = (&mut left.row_constructor, &mut right.row_constructor)
        else {
            return Err(SQLError::Internal(
                "ROW analysis lost its input fields".into(),
            ));
        };
        crate::type_resolution::row_comparison::validate_width(left.len(), right.len(), distinct)?;
        let ordered = !distinct && left.len() > 1;
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut operators = uqa_core::memory::ProductionVec::new(control);
        let mut interpretations = uqa_core::memory::ProductionVec::new(control);
        for (left, right) in left.iter_mut().zip(right) {
            let derivation = left.derivation.combine(right.derivation);
            let ([left, right], binding) = self.comparison_selection(op, left, right)?;
            if let Some(binding) = binding {
                let oid = binding
                    .operator_oid()
                    .ok_or_else(|| SQLError::Internal("missing selected row operator".into()))?
                    .get();
                if ordered {
                    let choices = self
                        .routines
                        .enum_labels()
                        .ok_or_else(|| SQLError::Internal("missing row operator catalog".into()))?
                        .value_row_strategies(oid, &control)?;
                    interpretations.push_produced(choices)?;
                    if target.is_some() {
                        operators
                            .push_produced(control.finish(oid, control.empty_reservation())?)?;
                    }
                } else if let Some(target) = target {
                    self.retain_operator_subquery_test(target, binding)?;
                }
                continue;
            }
            if ordered {
                let operator = op.catalog_entry([&left, &right], &control)?;
                interpretations.push_produced(builtin_interpretations(operator, &control)?)?;
                if target.is_some() {
                    let oid = u32::try_from(operator.oid).expect("selected operator OID");
                    operators.push_produced(control.finish(oid, control.empty_reservation())?)?;
                }
            } else if let Some(target) = target {
                self.retain_scalar_subquery_test(target, op, [&left, &right], derivation)?;
            }
        }
        if ordered {
            let selected = crate::type_resolution::row_comparison::interpretation(
                op.name(),
                &interpretations.finish()?,
            )?;
            if let Some(target) = target {
                let (operators, memory) = operators.finish()?.into_parts();
                self.parameters.retain_subquery_test(
                    target,
                    control.finish(
                        crate::ir::BoundSubqueryTest::Comparison {
                            strategy: selected.operator,
                            operators,
                        },
                        memory,
                    )?,
                )?;
            }
        }
        Ok(())
    }

    /// Match the selected routine's named row type before evaluating its arguments.
    pub(super) fn coerce_row_argument(
        &mut self,
        value: &mut ExpressionType,
        target: &ColumnType,
    ) -> Result<(), SQLError> {
        if let Some(fields) = self.row_argument_fields(value, target)? {
            value.row_constructor = Some(crate::catalog::work::inline(
                self.coerce_row_constructor(fields, target, CastContext::Implicit, &mut ()),
            )?);
        }
        Ok(())
    }

    fn row_argument_fields(
        &self,
        value: &mut ExpressionType,
        target: &ColumnType,
    ) -> Result<Option<AnalysisVec<ExpressionType>>, SQLError> {
        if value.ty.as_deref() != Some(&ColumnType::Record)
            || !matches!(
                crate::type_resolution::base_type(target),
                ColumnType::Composite(_)
            )
        {
            return Ok(None);
        }
        if let Some(fields) = value.take_anonymous_constructor() {
            return Ok(Some(fields));
        }
        let control = self.scope.control();
        if value.record_origin != super::parameters::RecordOrigin::WholeRow {
            return Err(crate::type_resolution::composite_rows::row_error(
                target,
                None,
                self.routines,
                &control,
            )?);
        }
        let descriptor = value
            .record_descriptor
            .as_ref()
            .expect("a whole row has a descriptor");
        let mut fields = AnalysisVec::new(&control);
        fields.reserve(descriptor.fields.len(), &control)?;
        for ty in descriptor.types.iter() {
            control.check()?;
            let mut field = ExpressionType::resolved(None);
            field.replace_type(
                ty.as_ref()
                    .map(|ty| ty.clone_with_control(&control))
                    .transpose()?,
                &control,
            )?;
            fields.push(field, &control)?;
        }
        Ok(Some(fields))
    }

    pub(super) async fn coerce_row_constructor<W: crate::catalog::work::Work + Send>(
        &mut self,
        fields: AnalysisVec<ExpressionType>,
        target: &ColumnType,
        context: CastContext,
        work: &mut W,
    ) -> Result<AnalysisVec<ExpressionType>, SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut input = crate::catalog::work::ReferenceWork {
            control: &control,
            work,
        };
        let mut base = target;
        while let ColumnType::Domain { base: nested, .. } = base {
            input.checkpoint().await?;
            base = nested;
        }
        let ColumnType::Composite(reference) = base else {
            return Ok(fields);
        };
        let descriptor = if W::MAY_SUSPEND {
            crate::expr::composites::begin_descriptor(
                self.routines.composite_types(),
                reference.oid,
                &control,
            )?
            .required(reference.oid, &control, input.work)
            .await?
        } else {
            crate::expr::composites::descriptor_with_control(
                self.routines.composite_types(),
                reference.oid,
                &control,
            )?
        };
        let width = fields.len();
        let mut fields = fields.into_iter().enumerate();
        let mut physical = AnalysisVec::new(&control);
        let attributes = descriptor.physical_attributes();
        physical.reserve(attributes.len(), &control)?;
        for attribute in attributes {
            input.checkpoint().await?;
            let Some(attribute) = attribute else {
                physical.push(
                    ExpressionType::resolved(Some(DROPPED_ROW_FIELD_TYPE)),
                    &control,
                )?;
                continue;
            };
            let Some((index, mut field)) = fields.next() else {
                return Err(row_cast_error(
                    target,
                    "Input has too few columns.".into(),
                    Some(self.routines),
                ));
            };
            crate::type_resolution::composite_rows::validate_field_cast_with_control(
                target,
                field.ty.as_deref(),
                &attribute.ty,
                index + 1,
                context,
                self.routines,
                &self.scope.control(),
            )?;
            let nested = if context == CastContext::Implicit {
                self.row_argument_fields(&mut field, &attribute.ty)?
            } else {
                field.take_anonymous_constructor()
            };
            if let Some(nested) = nested {
                field.row_constructor = Some(crate::catalog::work::nested!(
                    W::MAY_SUSPEND,
                    control,
                    self.coerce_row_constructor(nested, &attribute.ty, context, input.work)
                )?);
            }
            let derivation = field.derivation.coerce(field.ty.as_deref(), &attribute.ty);
            self.parameters.coerce_unknown(&mut field, &attribute.ty)?;
            if field.ty.as_deref() != Some(&attribute.ty) {
                field.replace_type(Some(attribute.ty.clone_with_control(&control)?), &control)?;
            }
            field.derivation = derivation;
            if !matches!(attribute.ty, ColumnType::Record | ColumnType::Composite(_)) {
                field.row_constructor = None;
            }
            physical.push(field, &control)?;
        }
        validate_width(
            target,
            width,
            descriptor.attributes.len(),
            Some(self.routines),
        )?;
        Ok(physical)
    }
}

fn builtin_interpretations(
    operator: crate::type_resolution::BinaryOperatorCatalogEntry,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<uqa_core::memory::Produced<Vec<(i64, i64)>>, SQLError> {
    let mut choices = uqa_core::memory::ProductionVec::new(*control);
    for choice in operator.row_comparison_interpretations() {
        choices.push_produced(control.finish(choice, control.empty_reservation())?)?;
    }
    Ok(choices.finish()?)
}
