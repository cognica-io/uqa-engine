//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{call::BindingCall, FunctionTypeResolver};
use crate::{
    ast::{ColumnType, FunctionBinding},
    schema::ScalarTypeSchema,
    SQLError, SQLParam, ScalarExpr,
};
use uqa_core::{
    memory::{MemoryReservation, Produced, ProductionControl},
    Value,
};
mod arrays;
mod collations;
mod comparison;
mod concat;
mod context;
mod enums;
mod helpers;
mod membership;
mod owned;
pub(crate) use owned::{bind_stored_inputs_owned, common_input_keeps_type};
pub use owned::{bind_type_introspection_owned, validate_catalog_literals_with_control};
mod pattern;

/// Bind polymorphic type-introspection calls and common-type coercions while the input schema still carries declared SQL types.
pub fn bind_type_introspection(
    expression: ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
) -> ScalarExpr {
    bind_ordinary(expression, schema, params, None)
}

/// Bind type-introspection calls with access to catalog-backed function and aggregate overloads.
pub fn bind_type_introspection_with_resolver(
    expression: ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
) -> ScalarExpr {
    bind_ordinary(expression, schema, params, Some(resolver))
}

/// Bind an admitted scalar tree while every new type name, cast and selected-call allocation remains under the original tree's allowance and both cancellation scopes.
pub fn bind_type_introspection_with_control(
    expression: Produced<ScalarExpr>,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Produced<ScalarExpr>, SQLError> {
    bind_owned(
        expression,
        schema,
        params,
        None,
        control,
        LiteralBinding::Ordinary,
    )
}

/// Convert the `unknown` literals that binding coerces to catalog enum types, reporting the first invalid input as `PostgreSQL` parse analysis does. Binding at execution then folds the same literals without failing.
pub fn validate_catalog_literals(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
) -> Result<(), SQLError> {
    validate_catalog_literals_with_control(
        expression,
        schema,
        params,
        resolver,
        &ProductionControl::uncontrolled(),
    )
}

/// Bind a copy of a stored expression as parse analysis does, so the caller can keep the enum constants that binding coerces from `unknown` literals. Returns `None` when the statement catalog defines no enum type. Input that no label matches stays unconverted for the literal's own validation to report.
pub fn bind_catalog_constants(
    expression: &ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
) -> Result<Option<ScalarExpr>, SQLError> {
    if !resolver
        .enum_labels()
        .is_some_and(crate::expr::enums::EnumLabelCatalog::has_enum_types)
    {
        return Ok(None);
    }
    let control = ProductionControl::uncontrolled();
    let expression = control.finish(expression.clone(), None)?;
    bind_owned(
        expression,
        schema,
        params,
        Some(resolver),
        &control,
        LiteralBinding::Ordinary,
    )?
    .into_uncontrolled()
    .map(Some)
    .map_err(|_| SQLError::Internal("uncontrolled binding retained a reservation".into()))
}

/// Preserve input constants only at the stored-expression binding boundary, where catalog input functions may run once and their result survives reopening.
pub(super) fn bind_stored_inputs(
    expression: ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
) -> Result<ScalarExpr, SQLError> {
    let control = ProductionControl::uncontrolled();
    let expression = control.finish(expression, None)?;
    bind_owned(
        expression,
        schema,
        params,
        Some(resolver),
        &control,
        LiteralBinding::Stored,
    )?
    .into_uncontrolled()
    .map_err(|_| SQLError::Internal("stored binding retained a reservation".into()))
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum LiteralBinding {
    Ordinary,
    Validate,
    Stored,
}

fn bind_ordinary(
    expression: ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: Option<&dyn FunctionTypeResolver>,
) -> ScalarExpr {
    let control = ProductionControl::uncontrolled();
    let expression = control
        .finish(expression, None)
        .expect("ordinary scalar owner");
    bind_owned(
        expression,
        schema,
        params,
        resolver,
        &control,
        LiteralBinding::Ordinary,
    )
    .expect("ordinary binding cannot be cancelled or limited")
    .into_uncontrolled()
    .expect("ordinary binding has no reservation")
}

/// The stored statement traversal has already bound each child, including any
/// subqueries in its lexical scope. Only the current operator still needs a call.
pub(crate) fn bind_stored_operator(
    expression: &mut ScalarExpr,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: &dyn FunctionTypeResolver,
    control: &ProductionControl<'_>,
    memory: &mut Option<MemoryReservation>,
) -> Result<bool, SQLError> {
    let mut binder = Binder::stored(schema, params, resolver, control, memory);
    if let ScalarExpr::Func { binding, args, .. } = expression {
        if binding
            .as_ref()
            .and_then(|b| b.dispatch)
            .is_some_and(crate::ast::FunctionDispatch::comparison_operands)
        {
            binder.coerce_operator_operands(binding, args)?;
            return Ok(true);
        }
    }
    let Some(selected) = binder.selected_operator(expression)? else {
        return Ok(false);
    };
    let source = std::mem::replace(expression, ScalarExpr::Literal(Value::Null));
    *expression = binder.operator_call(source, selected, false)?;
    Ok(true)
}

struct RootOwner {
    expression: ScalarExpr,
    memory: Option<MemoryReservation>,
}

fn bind_owned(
    expression: Produced<ScalarExpr>,
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: Option<&dyn FunctionTypeResolver>,
    control: &ProductionControl<'_>,
    literal_binding: LiteralBinding,
) -> Result<Produced<ScalarExpr>, SQLError> {
    assert!(
        control.budget().is_none() || resolver.is_none(),
        "controlled binding cannot invoke an unowned catalog resolver"
    );
    let expression = super::call::check_owner(expression, control)?;
    let (expression, memory) = expression.into_parts();
    let mut root = RootOwner { expression, memory };
    let expression = std::mem::replace(&mut root.expression, ScalarExpr::Literal(Value::Null));
    root.expression = Binder {
        context: context::BinderContext {
            schema,
            params,
            resolver,
            control: *control,
            literal_binding,
        },
        memory: &mut root.memory,
    }
    .bind(expression)?;
    Ok(control.finish(root.expression, root.memory)?)
}

struct Binder<'a, 'b> {
    context: context::BinderContext<'a>,
    memory: &'b mut Option<MemoryReservation>,
}

impl<'a> std::ops::Deref for Binder<'a, '_> {
    type Target = context::BinderContext<'a>;

    fn deref(&self) -> &Self::Target {
        &self.context
    }
}

impl<'a, 'b> Binder<'a, 'b> {
    fn stored(
        schema: &'a dyn ScalarTypeSchema,
        params: &'a [SQLParam],
        resolver: &'a dyn FunctionTypeResolver,
        control: &ProductionControl<'a>,
        memory: &'b mut Option<MemoryReservation>,
    ) -> Self {
        let context = context::BinderContext {
            schema,
            params,
            resolver: Some(resolver),
            control: *control,
            literal_binding: LiteralBinding::Stored,
        };
        Self { context, memory }
    }

    fn coerce_arguments(
        &mut self,
        arguments: &mut [ScalarExpr],
        targets: &[ColumnType],
    ) -> Result<(), SQLError> {
        for (argument, target) in arguments.iter_mut().zip(targets) {
            self.operand_cast(argument, target)?;
        }
        Ok(())
    }
}

impl super::NumericOperatorTypes {
    /// Install the winning signature's conversions before the stored operator
    /// acquires its identity. Subsequent analysis uses that identity directly.
    pub(crate) fn coerce_stored_operands(
        &self,
        arguments: &mut [ScalarExpr],
        schema: &dyn ScalarTypeSchema,
        params: &[SQLParam],
        resolver: &dyn FunctionTypeResolver,
        control: &ProductionControl<'_>,
        memory: &mut Option<MemoryReservation>,
    ) -> Result<(), SQLError> {
        Binder::stored(schema, params, resolver, control, memory)
            .coerce_arguments(arguments, &self.arguments)
    }
}

impl Binder<'_, '_> {
    fn bind(&mut self, expression: ScalarExpr) -> Result<ScalarExpr, SQLError> {
        self.context.control.check()?;
        if let Some(selected) = self.context.selected_operator(&expression)? {
            return self.operator_call(expression, selected, true);
        }
        match expression {
            ScalarExpr::Func {
                name,
                binding,
                args,
                distinct,
                order_syntax,
                order_by,
                filter,
            } => self.bind_call(BindingCall {
                name,
                binding,
                arguments: args,
                distinct,
                order_syntax,
                order_by,
                filter,
            }),
            ScalarExpr::Collated {
                mut expr,
                ty,
                collation,
            } => {
                self.in_place(&mut expr)?;
                Ok(ScalarExpr::Collated {
                    expr,
                    ty,
                    collation,
                })
            }
            other => self.bind_structural(other),
        }
    }

    #[expect(
        clippy::too_many_lines,
        reason = "one expression transform preserves traversal and coercion order"
    )]
    fn bind_structural(&mut self, mut expression: ScalarExpr) -> Result<ScalarExpr, SQLError> {
        if let ScalarExpr::InSubquery { expr, .. } | ScalarExpr::QuantifiedSubquery { expr, .. } =
            &mut expression
        {
            if let Some(depth) = self.quantified_row_casts(expr)? {
                for _ in 0..depth {
                    let ScalarExpr::Cast { expr: inner, .. } =
                        std::mem::replace(expr.as_mut(), ScalarExpr::Star)
                    else {
                        unreachable!("analyzed row coercion")
                    };
                    *expr = inner;
                }
                if !matches!(**expr, ScalarExpr::Row(_)) {
                    let row = expr.copy_for_rewrite(&self.control)?;
                    let fields = self.quantified_fields(row);
                    let fields = if self.literal_binding == LiteralBinding::Ordinary {
                        self.semantic(fields)?
                    } else {
                        Some(fields?)
                    };
                    if let Some(row) = fields {
                        **expr = self.retain(row.finish(&self.control)?);
                    }
                }
            }
            self.in_place(expr)?;
            return Ok(expression);
        }
        Ok(match expression {
            ScalarExpr::Array(mut items) => {
                self.items(&mut items)?;
                self.common_expressions(&mut items)?;
                ScalarExpr::Array(items)
            }
            ScalarExpr::CompositeRow {
                mut items,
                binding,
                mut bound_type,
            } => {
                self.items(&mut items)?;
                if let Some(resolver) = self.resolver {
                    if let Some(ty) = self
                        .semantic(resolver.resolve_type_name(&binding.ty))?
                        .flatten()
                    {
                        bound_type = Some(ty);
                    }
                }
                ScalarExpr::CompositeRow {
                    items,
                    binding,
                    bound_type,
                }
            }
            ScalarExpr::Row(mut items) => {
                self.items(&mut items)?;
                ScalarExpr::Row(items)
            }
            ScalarExpr::Binary {
                op,
                mut lhs,
                mut rhs,
            } => {
                let operands = self
                    .semantic(self.binary_operand_types(op, &lhs, &rhs))?
                    .flatten();
                let op = self.comparison_operator(op, &lhs, &rhs, operands.as_deref())?;
                let real_inputs = operands.as_deref().map_or([false; 2], |types| {
                    [
                        matches!(types[0], ColumnType::Real),
                        matches!(types[1], ColumnType::Real),
                    ]
                });
                self.in_place(&mut lhs)?;
                self.in_place(&mut rhs)?;
                self.coerce_comparison(operands, &mut lhs, &mut rhs)?;
                if matches!(
                    op,
                    crate::ast::BinaryOp::Add
                        | crate::ast::BinaryOp::Subtract
                        | crate::ast::BinaryOp::Multiply
                        | crate::ast::BinaryOp::Divide
                ) {
                    // Value erases float width. Runtime evaluation retains each selected real input even when SQL analysis needs no conversion.
                    if real_inputs[0] {
                        self.wrap_declared(&mut lhs, &ColumnType::Real)?;
                    }
                    if real_inputs[1] {
                        self.wrap_declared(&mut rhs, &ColumnType::Real)?;
                    }
                }
                ScalarExpr::Binary { op, lhs, rhs }
            }
            ScalarExpr::UnaryMinus(mut inner) => {
                let source = self.semantic(self.infer(&inner))?.flatten();
                let source = source
                    .map(|ty| {
                        self.semantic(super::operators::unary_minus_result_type_with_control(
                            &ty,
                            &self.context.control,
                        ))
                    })
                    .transpose()?
                    .flatten();
                self.in_place(&mut inner)?;
                if let Some(source) = source {
                    self.wrap_declared(&mut inner, &source)?;
                }
                ScalarExpr::UnaryMinus(inner)
            }
            ScalarExpr::Not(mut inner) => {
                self.in_place(&mut inner)?;
                ScalarExpr::Not(inner)
            }
            ScalarExpr::And(mut items) => {
                self.items(&mut items)?;
                ScalarExpr::And(items)
            }
            ScalarExpr::Or(mut items) => {
                self.items(&mut items)?;
                ScalarExpr::Or(items)
            }
            ScalarExpr::IsNull { mut expr, negated } => {
                self.in_place(&mut expr)?;
                ScalarExpr::IsNull { expr, negated }
            }
            ScalarExpr::Between {
                mut expr,
                mut low,
                mut high,
            } => {
                let types = [
                    self.semantic(self.binary_operand_types(
                        crate::ast::BinaryOp::GreaterEqual,
                        &expr,
                        &low,
                    ))?
                    .flatten(),
                    self.semantic(self.binary_operand_types(
                        crate::ast::BinaryOp::LessEqual,
                        &expr,
                        &high,
                    ))?
                    .flatten(),
                ];
                self.in_place(&mut expr)?;
                self.in_place(&mut low)?;
                self.in_place(&mut high)?;
                self.coerce_between(types, &mut expr, &mut low, &mut high)?;
                ScalarExpr::Between { expr, low, high }
            }
            ScalarExpr::InList {
                mut expr,
                mut list,
                negated,
            } => {
                self.in_place(&mut expr)?;
                self.items(&mut list)?;
                self.coerce_in_list(expr, list, negated)?
            }
            ScalarExpr::WindowCall {
                name,
                mut args,
                mut spec,
                mut filter,
                modifiers,
            } => {
                self.items(&mut args)?;
                if let Some(filter) = filter.as_deref_mut() {
                    self.in_place(filter)?;
                }
                self.items(&mut spec.partition_by)?;
                for order in &mut spec.order_by {
                    self.in_place(&mut order.expr)?;
                }
                if let Some(frame) = spec.frame.as_mut() {
                    self.frame_bound(&mut frame.start)?;
                    self.frame_bound(&mut frame.end)?;
                }
                ScalarExpr::WindowCall {
                    name,
                    args,
                    spec,
                    filter,
                    modifiers,
                }
            }
            ScalarExpr::Case {
                mut base,
                mut when,
                mut else_branch,
            } => {
                if let Some(base) = base.as_deref_mut() {
                    self.in_place(base)?;
                }
                for (condition, result) in &mut when {
                    self.in_place(condition)?;
                    self.in_place(result)?;
                }
                if let Some(otherwise) = else_branch.as_deref_mut() {
                    self.in_place(otherwise)?;
                }
                if base.is_some() {
                    let ty = self.common_type(
                        base.iter()
                            .map(Box::as_ref)
                            .chain(when.iter().map(|(condition, _)| condition)),
                    )?;
                    if let Some(ty) = ty {
                        if let Some(base) = base.as_deref_mut() {
                            self.common_cast(base, &ty)?;
                        }
                        for (condition, _) in &mut when {
                            self.common_cast(condition, &ty)?;
                        }
                    }
                }
                // `transformCaseExpr` selects the result type with the ELSE result first.
                let ty = self.common_type(
                    else_branch
                        .iter()
                        .map(Box::as_ref)
                        .chain(when.iter().map(|(_, result)| result)),
                )?;
                if let Some(ty) = ty {
                    for (_, result) in &mut when {
                        self.common_cast(result, &ty)?;
                    }
                    if let Some(otherwise) = else_branch.as_deref_mut() {
                        self.common_cast(otherwise, &ty)?;
                    }
                }
                ScalarExpr::Case {
                    base,
                    when,
                    else_branch,
                }
            }
            ScalarExpr::Cast {
                mut expr,
                ty,
                implicit,
            } => {
                let target = self.context.cast_target(&ty)?;
                if self
                    .context
                    .cast_preserves_operand(target.as_deref(), &expr)?
                {
                    return self.bind(*expr);
                }
                if self.context.control.budget().is_none() {
                    if let Some(element) = self.context.array_constructor_element(
                        &expr,
                        target.as_deref(),
                        implicit,
                    )? {
                        let ScalarExpr::Array(items) = expr.as_mut() else {
                            unreachable!()
                        };
                        self.fold_enum_array_items(items, element)?;
                    }
                }
                let inputs = self
                    .context
                    .cast_inputs(target.as_deref(), implicit, &expr)?;
                self.in_place(&mut expr)?;
                if let Some(folded) = self.fold_explicit_enum_cast(&expr, &ty)? {
                    return Ok(folded);
                }
                if let Some(cast) = inputs.function {
                    return self.cast_call(*expr, cast);
                }
                if self.context.cast_keeps_column(target.as_deref(), &expr)? {
                    return Ok(*expr);
                }
                if let Some(source) = inputs.source {
                    self.wrap_declared(&mut expr, &source)?;
                }
                if self.literal_binding == LiteralBinding::Stored {
                    self.read_explicit_literal_input(&mut expr, &ty)?;
                }
                ScalarExpr::Cast { implicit, expr, ty }
            }
            other => other,
        })
    }

    fn bind_call(&mut self, mut call: BindingCall) -> Result<ScalarExpr, SQLError> {
        self.items(&mut call.arguments)?;
        if call
            .binding
            .as_ref()
            .and_then(FunctionBinding::operator_oid)
            .is_some()
        {
            return Ok(call.into_expression());
        }
        if self.bind_collation(&mut call)? || self.coerce_pattern_call(&mut call)? {
            return Ok(call.into_expression());
        }
        for order in &mut call.order_by {
            self.in_place(&mut order.expr)?;
        }
        if let Some(filter) = call.filter.as_deref_mut() {
            self.in_place(filter)?;
        }
        let schema = self.schema;
        let params = self.params;
        let resolver = self.resolver;
        let control = self.context.control;
        let mut infer = |expression: &ScalarExpr| {
            super::scalar_type_inner_with_control(expression, schema, params, resolver, &control)
        };
        let dispatch = call.binding.as_ref().and_then(|binding| binding.dispatch);
        if let Some(inputs) = dispatch.and_then(crate::ast::FunctionDispatch::assignment_inputs) {
            self.coerce_arguments(&mut call.arguments, inputs)?;
            return Ok(call.into_expression());
        }
        if dispatch.is_some_and(crate::ast::FunctionDispatch::is_concatenation) {
            self.coerce_concat_call(&mut call)?;
            return Ok(call.into_expression());
        }
        if let Some(operator) = super::OperatorCall::from_dispatch(&call.name, dispatch)? {
            let binding = call.binding.as_mut().expect("structural operator");
            let mut common = |expression: &ScalarExpr| {
                super::common::common_context_expression_type_with_control(
                    expression, schema, params, resolver, &control,
                )
            };
            let selected = if control.budget().is_none() {
                super::operators::numeric::bind_call(
                    operator,
                    binding,
                    &call.arguments,
                    schema,
                    params,
                    resolver,
                )
            } else {
                super::operators::numeric::bind_call_in_place_with_control(
                    operator,
                    binding,
                    &call.arguments,
                    self.memory,
                    &mut common,
                    resolver,
                    &control,
                )?
            };
            // The selected types include the identities of polymorphic operands.
            if let Some(selected) = selected {
                self.coerce_arguments(&mut call.arguments, &selected.arguments)?;
            }
            return Ok(call.into_expression());
        }
        if crate::catalog::operators::CollectionOperator::from_call(
            &call.name,
            call.binding.as_ref(),
        )
        .is_some()
        {
            if control.budget().is_none() {
                super::containment::bind_unknown_arguments(
                    &mut call.arguments,
                    schema,
                    params,
                    resolver,
                );
            } else {
                super::containment::bind_unknown_arguments_in_place_with_control(
                    &mut call,
                    self.memory,
                    &mut infer,
                    &control,
                )?;
            }
        }
        if helpers::is_common_type_function(&call.name, call.binding.as_ref()) {
            self.common_expressions(&mut call.arguments)?;
        }
        self.coerce_comparison_call(&mut call)?;
        self.coerce_compatible_array_call(&mut call)?;
        self.coerce_concat_call(&mut call)?;
        self.bind_optional_calls(&mut call, &mut infer)?;
        self.bind_enum_call(&mut call)?;
        Ok(call.into_expression())
    }
    fn operator_call(
        &mut self,
        expression: ScalarExpr,
        selected: crate::type_resolution::SelectedOperator,
        bind_children: bool,
    ) -> Result<ScalarExpr, SQLError> {
        let control = self.control;
        let mut arguments = uqa_core::memory::ProductionVec::new(control);
        let mut append = |value: ScalarExpr| -> Result<(), SQLError> {
            arguments.push_produced(control.finish(value, control.empty_reservation())?)?;
            Ok(())
        };
        match expression {
            ScalarExpr::Binary { lhs, rhs, .. } => {
                append(*lhs)?;
                append(*rhs)?;
            }
            ScalarExpr::UnaryMinus(inner) => append(*inner)?,
            ScalarExpr::Func { args, .. } => {
                for arg in args {
                    append(arg)?;
                }
            }
            _ => unreachable!("selected operator input"),
        }
        let mut args = self.retain(arguments.finish()?);
        for (arg, ty) in args.iter_mut().zip(selected.arguments.iter()) {
            if bind_children {
                self.in_place(arg)?;
            }
            self.common_cast(arg, ty)?;
        }
        let name = self.retain(control.copy_text(&selected.binding.name)?);
        Ok(ScalarExpr::Func {
            name: name.into(),
            binding: Some(self.retain(selected.binding)),
            args,
            distinct: false,
            order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
            order_by: Vec::new(),
            filter: None,
        })
    }

    fn cast_call(
        &mut self,
        expr: ScalarExpr,
        cast: crate::type_resolution::SelectedCast,
    ) -> Result<ScalarExpr, SQLError> {
        let binding = cast.binding;
        let name = self.control.copy_text(&binding.name)?;
        let mut args = uqa_core::memory::ProductionVec::new(self.control);
        // The parent already owns the argument payload. Only the new argument vector needs a reservation.
        args.push_produced(
            self.control
                .finish(expr, self.control.empty_reservation())?,
        )?;
        for value in cast.arguments.values() {
            args.push_produced(
                self.control
                    .finish(ScalarExpr::Literal(value), self.control.empty_reservation())?,
            )?;
        }
        Ok(ScalarExpr::Func {
            name: self.retain(name).into(),
            binding: Some(self.retain(binding)),
            args: self.retain(args.finish()?),
            distinct: false,
            order_syntax: crate::ast::FunctionOrderSyntax::Ordinary,
            order_by: Vec::new(),
            filter: None,
        })
    }
}

impl BindingCall {
    fn into_expression(self) -> ScalarExpr {
        ScalarExpr::Func {
            name: self.name,
            binding: self.binding,
            args: self.arguments,
            distinct: self.distinct,
            order_syntax: self.order_syntax,
            order_by: self.order_by,
            filter: self.filter,
        }
    }
}

#[cfg(test)]
mod tests;
