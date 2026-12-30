//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cast, CASE, and window coercion rules for ordered parameter analysis.

use crate::binding::preparation::{LiteralInput, SchemaContext};

use super::{ColumnType, ExpressionType, Preparation, QueryPlan, RowSchema, SQLError, ScalarExpr};
use crate::ast::BinaryOp;
use crate::catalog::collations::derivation::Derivation;
use crate::semantics::sets::placement::SetPlacement;
use uqa_core::Value;

impl ExpressionType {
    /// A null literal has no input conversion to carry the common type.
    /// Its cast remains necessary after type selection updates the analysis.
    pub(super) fn needs_common_cast(
        &self,
        expression: &ScalarExpr,
        target: &ColumnType,
        control: &uqa_core::memory::ProductionControl<'_>,
    ) -> Result<bool, SQLError> {
        if matches!(expression, ScalarExpr::Literal(Value::Null)) {
            return Ok(true);
        }
        match self.ty.as_deref() {
            Some(source) => Ok(!crate::type_resolution::common_input_keeps_type(
                source, target, control,
            )?),
            None => Ok(false),
        }
    }
}

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) fn cast_expression_inline<W: crate::catalog::work::Work + Send>(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        crate::catalog::work::inline_with(|| {
            self.cast_expression(expression, input, subqueries, work)
        })
    }

    pub(super) async fn cast_expression<W: crate::catalog::work::Work + Send>(
        &mut self,
        expression: &ScalarExpr,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        let ScalarExpr::Cast { expr, ty, implicit } = expression else {
            unreachable!()
        };
        let target = self.type_name(ty)?;
        self.cast_to_type(
            expr,
            &target,
            (!implicit).then_some(expression),
            input,
            subqueries,
            work,
        )
        .await
    }

    fn cast_to_pseudo(
        &mut self,
        mut source: ExpressionType,
        target: &ColumnType,
    ) -> Result<ExpressionType, SQLError> {
        use crate::type_resolution::pseudo_cast::{self, Coercion};
        let owner = self.scope.control().capture();
        let control = owner.control();
        let coercion = pseudo_cast::select(
            target,
            source.ty.as_deref(),
            source.pseudo_cast_input(),
            &control,
        )?
        .expect("catalog pseudo-type target");
        match coercion {
            Coercion::Preserve => Ok(source),
            Coercion::Unknown => {
                let mut result = ExpressionType::unknown();
                result.mark_unknown_expression();
                Ok(result)
            }
            Coercion::Relabel(ty) | Coercion::InputFunction(ty) => {
                let ty = ty.clone_with_control(&control)?;
                self.parameters.coerce_unknown(&mut source, &ty)?;
                ExpressionType::resolved_produced(Some(ty), &control)
            }
        }
    }

    async fn cast_to_type<W: crate::catalog::work::Work + Send>(
        &mut self,
        expr: &ScalarExpr,
        target: &ColumnType,
        site: Option<&ScalarExpr>,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        work: &mut W,
    ) -> Result<ExpressionType, SQLError> {
        // Parse analysis converts an untyped literal with the enum's input function before any assignment checks.
        if let ScalarExpr::Literal(value @ (Value::Str(_) | Value::Null)) = expr {
            crate::expr::enums::fold_unknown_literal(self.routines.enum_labels(), value, target)?;
        }
        let array_type = crate::type_resolution::base_type(target);
        let mut source = if let (ScalarExpr::Array(expressions), ColumnType::Array(element)) =
            (expr, array_type)
        {
            let owner = self.scope.control().capture();
            let control = owner.control();
            let mut items = super::ownership::AnalysisVec::new(&control);
            for item in expressions {
                let value = if matches!(item, ScalarExpr::Array(_)) {
                    crate::catalog::work::nested!(
                        W::MAY_SUSPEND,
                        control,
                        self.cast_to_type(item, array_type, None, input, subqueries, work)
                    )?
                } else {
                    self.expression_with_work(item, input, subqueries, work)
                        .await?
                };
                items.push(value, &control)?;
            }
            for (expression, item) in expressions.iter().zip(&mut items) {
                crate::catalog::work::ReferenceWork {
                    control: &control,
                    work,
                }
                .checkpoint()
                .await?;
                let element = if matches!(item.ty.as_deref(), Some(ColumnType::Array(_))) {
                    array_type
                } else {
                    element.as_ref()
                };
                self.parameters.coerce_unknown(item, element)?;
                crate::type_resolution::validate_explicit_cast_with_control(
                    item.ty.as_deref(),
                    element,
                    self.routines.enum_labels(),
                    &control,
                )?;
                // An explicit array constructor coerces each input to the declared
                // element before common-type inference can mix distinct enum types.
                if let Some(source) = item.ty.as_deref() {
                    let context = crate::ast::CastContext::Explicit;
                    if source != element
                        && crate::type_resolution::declared_cast(
                            source,
                            element,
                            self.routines.enum_labels(),
                            context,
                        )
                        .is_some()
                    {
                        self.parameters.retain_coercion(
                            expression,
                            super::ownership::AnalysisType::from_produced(
                                element.clone_with_control(&control)?,
                                &control,
                            )?,
                            context,
                        )?;
                    }
                }
                item.derivation = cast_collation(expression, item, element)?;
            }
            ExpressionType::combined(Some(array_type.clone()), &items)
        } else {
            self.expression_with_work(expr, input, subqueries, work)
                .await?
        };
        if matches!(target, ColumnType::Pseudo(_) | ColumnType::AnyArray) {
            self.parameters
                .peel_pseudo_input_collation(expr, &mut source, target)?;
            return self.cast_to_pseudo(source, target);
        }
        if let Some(fields) = source.take_anonymous_constructor() {
            source.row_constructor = Some(
                self.coerce_row_constructor(
                    fields,
                    target,
                    crate::ast::CastContext::Explicit,
                    work,
                )
                .await?,
            );
        }
        self.finish_cast(expr, source, target, site)
    }

    pub(super) fn finish_cast(
        &mut self,
        expr: &ScalarExpr,
        mut source: ExpressionType,
        target: &ColumnType,
        site: Option<&ScalarExpr>,
    ) -> Result<ExpressionType, SQLError> {
        let initial_collation = cast_initial_collation(expr, &source, target)?;
        self.parameters.coerce_unknown(&mut source, target)?;
        crate::type_resolution::validate_explicit_cast_with_control(
            source.ty.as_deref(),
            target,
            self.routines.enum_labels(),
            &self.scope.control(),
        )?;
        if let Some(site) = site {
            if let Some(binding) = crate::type_resolution::select_declared_cast(
                source.ty.as_deref(),
                target,
                self.routines,
                crate::ast::CastContext::Explicit,
                &self.scope.control(),
            )? {
                self.parameters.retain_cast(site, binding)?;
            }
        }
        if source
            .ty
            .as_ref()
            .is_some_and(|source| crate::type_resolution::preserves_record_identity(source, target))
        {
            return Ok(source);
        }
        let mut result = ExpressionType::resolved(Some(target.clone()));
        result.derivation = cast_collation(expr, &source, target)?;
        result.initial_collation = initial_collation;
        if *target == ColumnType::Record {
            result.record_fields = source.record_fields;
            result.record_descriptor = source.record_descriptor;
            result.record_origin = source.record_origin;
        }
        if *target == ColumnType::Record
            || (matches!(target, ColumnType::Composite(_))
                && (source.ty.as_deref() == Some(&ColumnType::Record)
                    || source.ty.as_deref() == Some(target)))
        {
            result.row_constructor = source.row_constructor;
        }
        Ok(result)
    }

    pub(super) fn retain_common_input(
        &mut self,
        expression: &ScalarExpr,
        value: &ExpressionType,
        target: Option<&super::ownership::AnalysisType>,
    ) -> Result<(), SQLError> {
        if self.scope.preserve_syntax_shape {
            if let Some(target) = target {
                if value.needs_common_cast(expression, target, &self.scope.control())? {
                    self.parameters
                        .retain_input_coercion(expression, target.clone())?;
                }
            }
        }
        Ok(())
    }

    pub(super) fn case_expression(
        &mut self,
        base: Option<&ScalarExpr>,
        when: &[(ScalarExpr, ScalarExpr)],
        else_branch: Option<&ScalarExpr>,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ExpressionType, SQLError> {
        let calls = self.set_calls();
        let mut base = base
            .map(|base| self.expression(base, input, subqueries))
            .transpose()?;
        if let Some(base) = &mut base {
            self.parameters.coerce_unknown(base, &ColumnType::Text)?;
            base.derivation = base.derivation.case_reference();
        }
        let base_error = base
            .as_ref()
            .map_or(Derivation::None, |value| value.derivation.error_only());
        let mut conditions = Vec::new();
        let mut values = Vec::new();
        for (index, (condition, value)) in when.iter().enumerate() {
            let selected = if let Some(base) = &mut base {
                // The test compares a placeholder for the base, so only the WHEN value can make it return a set.
                let before = self.set_calls();
                let mut condition = self.expression(condition, input, subqueries)?;
                self.binary(BinaryOp::Equal, base, &mut condition)?;
                self.reject_set_inputs(before, || {
                    crate::semantics::sets::placement::set_argument_error("CASE/WHEN")
                })?;
                base.derivation.combine(condition.derivation).error_only()
            } else {
                self.boolean_expression(condition, input, subqueries, "CASE/WHEN")?
                    .derivation
                    .error_only()
            };
            if selected.error_only() != Derivation::None {
                conditions.push((index, selected));
            }
            values.push(self.expression(value, input, subqueries)?);
        }
        values.insert(
            0,
            else_branch
                .map(|other| self.expression(other, input, subqueries))
                .transpose()?
                .unwrap_or_else(ExpressionType::unknown),
        );
        let ty = self.common(crate::type_resolution::CommonTypeContext::Case, &mut values)?;
        self.reject_set_inputs(calls, || {
            crate::semantics::sets::placement::conditional_set_error(
                "set-returning functions are not allowed in CASE",
            )
        })?;
        // ELSE participates first in common-type selection but last in collation assignment.
        values.rotate_left(1);
        let mut conditions = conditions.into_iter().peekable();
        let mut selected = base_error;
        for (index, value) in values.iter().enumerate() {
            if conditions
                .peek()
                .is_some_and(|(position, _)| *position == index)
            {
                selected = selected.combine(conditions.next().unwrap().1);
            }
            if let Some(expression) = when
                .get(index)
                .map(|(_, expression)| expression)
                .or(else_branch)
            {
                self.retain_common_input(expression, value, ty.as_ref())?;
            }
            selected = selected.combine(value.derivation);
        }
        let mut result = ExpressionType::resolved_owned(ty);
        result.derivation = selected.result(result.derivation.oid());
        Ok(result)
    }

    pub(super) fn window_specification(
        &mut self,
        spec: &crate::ScalarWindowSpec,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<(), SQLError> {
        self.window_definition(spec, input, subqueries, None)
            .map(|_| ())
    }

    pub(super) fn window_definition(
        &mut self,
        spec: &crate::ScalarWindowSpec,
        input: &RowSchema,
        subqueries: &[QueryPlan],
        inherited: Option<&(usize, Option<super::ownership::AnalysisType>)>,
    ) -> Result<(usize, Option<super::ownership::AnalysisType>), SQLError> {
        let mut order_type = None;
        for item in &spec.order_by {
            let mut value = self.in_placement(SetPlacement::WindowDefinition, |analysis| {
                analysis.expression(&item.expr, input, subqueries)
            })?;
            self.parameters
                .coerce_unknown(&mut value, &ColumnType::Text)?;
            if let Some(ty) = &value.ty {
                crate::type_resolution::ComparisonSupport::ordering(item.descending)
                    .require_in_catalog(ty, self.routines)?;
            }
            self.parameters
                .collations
                .require_key(&item.expr, value.derivation)?;
            if order_type.is_none() {
                order_type = value.ty;
            }
        }
        for item in &spec.partition_by {
            let mut value = self.in_placement(SetPlacement::WindowDefinition, |analysis| {
                analysis.expression(item, input, subqueries)
            })?;
            self.parameters
                .coerce_unknown(&mut value, &ColumnType::Text)?;
            if let Some(ty) = &value.ty {
                crate::type_resolution::ComparisonSupport::Equality
                    .require_in_catalog(ty, self.routines)?;
            }
            self.parameters
                .collations
                .require_key(item, value.derivation)?;
        }
        let (order_count, order_type) = if spec.order_by.is_empty() {
            inherited.cloned().unwrap_or_default()
        } else {
            (spec.order_by.len(), order_type)
        };
        if let Some(frame) = &spec.frame {
            // An untyped offset takes the type an `unknown` literal would: `bigint` for `ROWS` and `GROUPS`, and for `RANGE` the offset type of the ordering column's `in_range` support. A `RANGE` frame without exactly one ordering column is rejected when the query is analyzed.
            for bound in [&frame.start, &frame.end] {
                if let crate::ScalarFrameBound::Preceding(value)
                | crate::ScalarFrameBound::Following(value) = bound
                {
                    let target = match frame.mode {
                        crate::ast::FrameMode::Range if order_count == 1 => {
                            Some(crate::range_frame_offset_type(order_type.as_deref(), None)?)
                        }
                        crate::ast::FrameMode::Range => None,
                        crate::ast::FrameMode::Rows | crate::ast::FrameMode::Groups => {
                            Some(ColumnType::BigInteger)
                        }
                    };
                    let mut value = self
                        .in_placement(SetPlacement::WindowFrame(frame.mode), |analysis| {
                            analysis.expression(value, input, subqueries)
                        })?;
                    if let Some(target) = &target {
                        self.parameters.coerce_unknown(&mut value, target)?;
                    }
                }
            }
        }
        Ok((order_count, order_type))
    }
}

/// Parse-time tuple descriptors see leaf constants/parameters and identity casts before enclosing cast expressions receive their collations.
fn cast_initial_collation(
    expression: &ScalarExpr,
    source: &ExpressionType,
    target: &ColumnType,
) -> Result<u32, SQLError> {
    use crate::catalog::type_metadata::{pg_type_collation_oid, pg_type_modifier, pg_type_oid};
    let default = u32::try_from(pg_type_collation_oid(target)).expect("cast target collation OID");
    if default == 0 {
        return Ok(0);
    }
    if crate::catalog::collations::expression::scalar_clause(expression)?.is_some() {
        return Ok(source.initial_collation);
    }
    let modifier = pg_type_modifier(target);
    if source.ty.as_deref().is_some_and(|source| {
        pg_type_oid(source) == pg_type_oid(target)
            && (modifier < 0 || pg_type_modifier(source) == modifier)
    }) {
        return Ok(source.initial_collation);
    }
    if source.is_sql_unknown()
        && modifier < 0
        && (!matches!(target, ColumnType::Domain { .. }) || source.is_unknown_parameter())
    {
        return Ok(default);
    }
    Ok(0)
}

fn cast_collation(
    expression: &ScalarExpr,
    source: &ExpressionType,
    target: &ColumnType,
) -> Result<Derivation, SQLError> {
    let selected = source.derivation.coerce(source.ty.as_deref(), target);
    // Coercion peels a direct COLLATE clause and reapplies it outside the converted value.
    if crate::catalog::type_metadata::pg_type_collation_oid(target) != 0
        && crate::catalog::collations::expression::scalar_clause(expression)?.is_some()
    {
        if let Derivation::Explicit(oid) = source.derivation {
            return Ok(selected.explicit(oid));
        }
    }
    Ok(selected)
}
