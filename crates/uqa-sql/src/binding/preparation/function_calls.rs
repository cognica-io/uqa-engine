//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Keep call selection separate from input coercion so modifiers precede input effects.

use crate::binding::preparation::{LiteralInput, SchemaContext};

use super::super::ordered_calls::Kind;
use super::ownership::{AnalysisType, AnalysisVec};
use super::{ColumnType, ExpressionType, Preparation, QueryPlan, RowSchema, SQLError, ScalarExpr};
use crate::ast::{BinaryOp, FunctionBinding};
use crate::catalog::collations::{derivation::Derivation, CollationSelection};
use crate::semantics::sets::placement::SetPlacement;
use crate::type_resolution::ResolvedFunctionOverload;
use uqa_core::memory::{OwnedProductionControl, Produced, ProductionVec};

pub(in crate::binding) struct ObservedFunctionArguments {
    pub(super) values: AnalysisVec<ExpressionType>,
    pub(super) names: Produced<Vec<Option<String>>>,
    pub(super) variadic: bool,
    control: OwnedProductionControl,
}

/// Procedure argument plans have separate subquery namespaces. The collation
/// rules for their typed values are shared with ordinary function calls.
pub(super) struct CallCollation {
    derivation: Derivation,
    collatable: bool,
}

impl CallCollation {
    pub(super) fn new() -> Self {
        Self {
            derivation: Derivation::None,
            collatable: false,
        }
    }

    pub(super) fn observe(&mut self, value: &ExpressionType) {
        self.derivation = self.derivation.combine(value.derivation);
        self.collatable |= value
            .ty
            .as_deref()
            .is_some_and(crate::schema::composites::type_is_collatable);
    }

    pub(super) fn selection(self) -> Result<Option<CollationSelection>, SQLError> {
        self.derivation.input_selection(self.collatable)
    }
}

pub(super) struct ObservedFunctionModifiers {
    pub(super) diagnostics: Derivation,
    order_types: AnalysisVec<Option<AnalysisType>>,
}

impl ObservedFunctionArguments {
    pub(in crate::binding) fn observe_argument(
        &self,
        binding: &mut FunctionBinding,
        observation: Option<crate::type_resolution::ArgumentObservation>,
    ) {
        if let (Some(observer), [argument]) = (observation, &self.values[..]) {
            let collation = u32::try_from(argument.derivation.oid()).expect("collation identity");
            binding.dispatch = Some(observer.bind(argument.ty.as_deref(), collation));
        }
    }

    pub(super) fn types(&self) -> Result<Produced<Vec<Option<ColumnType>>>, SQLError> {
        let control = self.control.control();
        let mut output = ProductionVec::new(control);
        output.reserve(self.values.len())?;
        for value in &self.values {
            let (ty, memory) = match value.ty.as_deref() {
                Some(ty) => {
                    let (ty, memory) = ty.clone_with_control(&control)?.into_parts();
                    (Some(ty), memory)
                }
                None => (None, control.empty_reservation()),
            };
            output.push_produced(control.finish(ty, memory)?)?;
        }
        Ok(output.finish()?)
    }

    /// `PostgreSQL`'s `inputcollid` for these coerced arguments, as `assign_collations_walker` merges the call's children: an explicit collation wins, a non-default implicit collation beats the default, and conflicting implicit collations leave zero. A collatable argument without a collation also leaves zero. A WITHIN GROUP call merges its direct arguments, and its aggregated argument only when it is the only one; a hypothetical-set call merges none of its paired arguments. `None` records that no argument is collatable.
    pub(in crate::binding) fn input_collation(
        &self,
        direct: usize,
        kind: Option<Kind>,
        within_group: bool,
    ) -> Result<Option<CollationSelection>, SQLError> {
        let contributing = if !within_group {
            &self.values[..]
        } else if matches!(kind, Some(Kind::Hypothetical)) {
            &self.values[..0]
        } else if self.values.len() == direct + 1 {
            &self.values[..]
        } else {
            &self.values[..direct.min(self.values.len())]
        };
        let mut collation = CallCollation::new();
        for value in contributing {
            collation.observe(value);
        }
        collation.selection()
    }

    pub(super) fn into_collated_result(
        mut self,
        ty: Option<AnalysisType>,
        binding: Option<&FunctionBinding>,
        additional: Derivation,
        distinct: bool,
        ordered_start: Option<usize>,
    ) -> ExpressionType {
        for (position, value) in self.values.iter_mut().enumerate() {
            if distinct || ordered_start.is_some_and(|start| position >= start) {
                value.derivation = value.derivation.key();
            }
        }
        collated_result(ty, &self.values, binding, additional)
    }
}

#[derive(Clone, Copy)]
enum FunctionSource {
    Callback(Kind),
    Catalog(Option<Kind>),
}

pub(super) struct SelectedFunctionArguments {
    fixed_parameters: Option<&'static [ColumnType]>,
    pub(super) observation: Option<crate::type_resolution::ArgumentObservation>,
    pub(super) overload: Option<Produced<ResolvedFunctionOverload>>,
    positions: Option<Produced<Vec<usize>>>,
    source: FunctionSource,
}

impl SelectedFunctionArguments {
    fn range_input_types<'a>(&'a self, written: Option<&'a FunctionBinding>) -> Option<&'a [u32]> {
        self.overload
            .as_ref()
            .map(|selected| &selected.binding)
            .or(written)
            .filter(|selected| selected.is_range_predicate_call())
            .and_then(FunctionBinding::output_types)
    }

    pub(super) fn is_runtime_callback(&self) -> bool {
        matches!(self.source, FunctionSource::Callback(_))
    }

    pub(super) fn kind(&self) -> Option<Kind> {
        match self.source {
            FunctionSource::Callback(kind) => Some(kind),
            FunctionSource::Catalog(kind) => kind,
        }
    }

    pub(super) fn validate_call_modifiers(
        &self,
        expression: &ScalarExpr,
        within_group: bool,
        arguments: &ObservedFunctionArguments,
    ) -> Result<(), SQLError> {
        let ScalarExpr::Func {
            name,
            binding,
            args,
            order_by,
            distinct,
            filter,
            ..
        } = expression
        else {
            unreachable!("function modifier scope");
        };
        self.validate_modifiers(
            name,
            binding.as_ref(),
            args,
            super::super::ordered_calls::Modifiers {
                direct: super::super::ordered_calls::DirectArguments::from(args.as_slice()),
                ordered: order_by.len(),
                within_group,
                distinct: *distinct,
                filtered: filter.is_some(),
            },
            arguments,
        )
    }

    pub(super) fn validate_modifiers(
        &self,
        name: &str,
        binding: Option<&FunctionBinding>,
        args: &[crate::ScalarExpr],
        modifiers: super::super::ordered_calls::Modifiers,
        arguments: &ObservedFunctionArguments,
    ) -> Result<(), SQLError> {
        let types = arguments.types()?;
        let kind = self
            .kind()
            .or(self.overload.as_ref().map(|_| Kind::Ordinary));
        kind.map_or(Ok(()), |kind| {
            super::super::ordered_calls::validate(name, kind, modifiers, &arguments.names, &types)
        })?;
        if self.is_runtime_callback() {
            return Ok(());
        }
        super::super::ordered_calls::validate_builtin_aggregate_arguments(
            name,
            self.overload
                .as_ref()
                .map(|selected| &selected.binding)
                .or(binding),
            args,
            || {
                crate::type_resolution::function_resolution_error(
                    "42883",
                    name,
                    &arguments.names,
                    &types,
                    "does not exist",
                )
            },
        )
    }
}

pub(super) enum FunctionResult {
    /// The original argument analysis selected a result, including a deferred UQA result.
    Selected(Option<AnalysisType>),
    Bound(AnalysisType, Produced<FunctionBinding>),
    Unselected,
}

impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    /// Borrow the original direct and ordered children: their input leaf identities
    /// must survive until the retained constants are applied to the original plan.
    pub(super) fn observe_function_arguments(
        &mut self,
        name: &str,
        binding: Option<&FunctionBinding>,
        args: &[ScalarExpr],
        ordered: &[crate::ScalarOrder],
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ObservedFunctionArguments, SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let arguments = crate::ir::scalar_call_arguments_with_control(args, &control)?;
        let mut values = AnalysisVec::new(&control);
        values.reserve(arguments.len() + ordered.len(), &control)?;
        let mut names = ProductionVec::new(control);
        names.reserve(arguments.len() + ordered.len())?;
        let operator = crate::registry::field_operator(
            args,
            ordered.len(),
            input,
            self.routines,
            name,
            binding,
            &control,
        )?;
        for (index, argument) in arguments.iter().enumerate() {
            let value = if crate::semantics::is_operator_field_argument(operator, args, index)? {
                ExpressionType::resolved(Some(ColumnType::Text))
            } else {
                self.expression(argument.value, input, subqueries)?
            };
            values.push(value, &control)?;
            let (name, memory) = match argument.name {
                Some(name) => {
                    let (name, memory) = control.copy_text(name)?.into_parts();
                    (Some(name), memory)
                }
                None => (None, control.empty_reservation()),
            };
            names.push_produced(control.finish(name, memory)?)?;
        }
        if !ordered.is_empty() {
            if let Some(levels) = self.schema_expression.aggregate_levels() {
                levels.finish_direct_arguments();
            }
        }
        for order in ordered {
            values.push(self.expression(&order.expr, input, subqueries)?, &control)?;
            names.push_produced(control.finish(None, control.empty_reservation())?)?;
        }
        Ok(ObservedFunctionArguments {
            values,
            names: names.finish()?,
            variadic: arguments.iter().any(|argument| argument.explicit_variadic),
            control: owner,
        })
    }

    pub(super) fn select_function_arguments(
        &mut self,
        name: &str,
        binding: Option<&FunctionBinding>,
        args: &[ScalarExpr],
        arguments: &ObservedFunctionArguments,
    ) -> Result<SelectedFunctionArguments, SQLError> {
        if let Some(kind) = Kind::callback(self.routines, name, binding, &self.scope.control())? {
            return Ok(SelectedFunctionArguments {
                fixed_parameters: None,
                observation: None,
                overload: None,
                positions: None,
                source: FunctionSource::Callback(kind),
            });
        }
        let types = arguments.types()?;
        let call = crate::type_resolution::RoutineCallDescriptor {
            argument_names: &arguments.names,
            argument_types: &types,
            explicit_variadic: arguments.variadic,
        };
        let mut kind = None;
        let mut observation = None;
        let mut fixed_parameters = None;
        let (overload, positions) = if binding
            .is_some_and(|b| b.operator_oid().is_some() || b.scalar_operator().is_some())
            || matches!(
                binding.and_then(|binding| binding.dispatch),
                Some(
                    crate::ast::FunctionDispatch::NumericOperator(_)
                        | crate::ast::FunctionDispatch::JSONExtract { .. }
                        | crate::ast::FunctionDispatch::CatalogBinary
                        | crate::ast::FunctionDispatch::BinaryCast(_)
                        | crate::ast::FunctionDispatch::InputOutputCast(_)
                        | crate::ast::FunctionDispatch::Pattern { .. }
                        | crate::ast::FunctionDispatch::PatternEscape { .. }
                )
            )
            || binding
                .and_then(|binding| binding.dispatch)
                .is_some_and(crate::ast::FunctionDispatch::is_concatenation)
            || binding.is_some_and(FunctionBinding::is_polymorphic_builtin_syntax)
        {
            (None, None)
        } else if let Some(selected) =
            call.resolve_catalog_scalar(name, binding, Some(self.routines), &self.scope.control())?
        {
            (Some(selected), None)
        } else if let Some(fixed) = crate::type_resolution::resolve_fixed_builtin_call_with_control(
            name,
            binding,
            &arguments.names,
            &types,
            arguments.variadic,
            Some(self.routines),
            &self.scope.control(),
        )? {
            observation = fixed.argument_observation;
            fixed_parameters = fixed.parameters;
            (Some(fixed.selected), fixed.builtin_argument_positions)
        } else if let Some(array) =
            crate::type_resolution::resolve_array_transform_call_with_control(
                name,
                binding,
                crate::type_resolution::ArrayTransformArguments {
                    expressions: args,
                    types: &types,
                    parameters: &self.parameters.values()?,
                    explicit_variadic: arguments.variadic,
                },
                self.routines,
                &self.scope.control(),
            )?
        {
            kind = Some(Kind::Ordinary);
            (array.overload, array.builtin_argument_positions)
        } else {
            (
                self.routines.resolve_function_overload_with_control(
                    name,
                    binding,
                    &arguments.names,
                    &types,
                    arguments.variadic,
                    &self.scope.control(),
                )?,
                None,
            )
        };
        Ok(SelectedFunctionArguments {
            fixed_parameters,
            observation,
            overload,
            positions,
            source: FunctionSource::Catalog(kind),
        })
    }

    pub(super) fn select_ordered_function_arguments(
        &mut self,
        name: &str,
        binding: Option<&FunctionBinding>,
        args: &[ScalarExpr],
        ordered: &[crate::ScalarOrder],
        arguments: &ObservedFunctionArguments,
    ) -> Result<SelectedFunctionArguments, SQLError> {
        if let Some((selected, kind)) = super::super::ordered_calls::resolve_with_control(
            name,
            binding,
            &arguments.names,
            &arguments.types()?,
            arguments.variadic,
            self.routines,
            &self.scope.control(),
        )? {
            Ok(SelectedFunctionArguments {
                fixed_parameters: None,
                observation: None,
                overload: Some(selected),
                positions: None,
                source: FunctionSource::Catalog(Some(kind)),
            })
        } else if ordered.is_empty() {
            self.select_function_arguments(name, binding, args, arguments)
        } else {
            let control = self.scope.control();
            let mut combined = ProductionVec::new(control);
            combined.reserve(args.len() + ordered.len())?;
            for argument in args.iter().chain(ordered.iter().map(|order| &order.expr)) {
                combined.push_produced(argument.copy_for_rewrite(&control)?.finish(&control)?)?;
            }
            let combined = combined.finish()?;
            self.select_function_arguments(name, binding, &combined, arguments)
        }
    }

    fn coerce_pattern_arguments(
        &mut self,
        dispatch: crate::ast::FunctionDispatch,
        arguments: &mut ObservedFunctionArguments,
    ) -> Result<FunctionResult, SQLError> {
        let types = arguments.types()?;
        if let Some(crate::ast::FunctionDispatch::PatternEscape { similar }) = Some(dispatch) {
            if !(1..=2).contains(&types.len()) {
                return Err(SQLError::Internal("invalid pattern escape operands".into()));
            }
            if arguments.values.iter().any(ExpressionType::is_deferred) {
                return Ok(FunctionResult::Selected(None));
            }
            let inputs = [
                types.first().and_then(Option::as_ref),
                types.get(1).and_then(Option::as_ref),
            ];
            let selected = crate::type_resolution::pattern::select_escape(
                similar,
                &inputs[..types.len()],
                &self.scope.control(),
            )?;
            for value in &mut arguments.values {
                self.parameters.coerce_unknown(value, &selected)?;
            }
            return Ok(FunctionResult::Selected(Some(AnalysisType::from_produced(
                selected,
                &self.scope.control(),
            )?)));
        }
        if let Some(crate::ast::FunctionDispatch::Pattern { operator, .. }) = Some(dispatch) {
            if arguments.values.iter().any(ExpressionType::is_deferred) {
                return Ok(FunctionResult::Selected(None));
            }
            if types.len() != 2 {
                return Err(SQLError::Internal(
                    "invalid pattern operator operands".into(),
                ));
            }
            let inputs = [
                types.first().and_then(Option::as_ref),
                types.get(1).and_then(Option::as_ref),
                types.get(2).and_then(Option::as_ref),
            ];
            let selected = crate::type_resolution::pattern::select(
                operator,
                &inputs[..types.len()],
                &self.scope.control(),
            )?;
            for (position, value) in arguments.values.iter_mut().enumerate() {
                self.parameters
                    .coerce_unknown(value, selected.argument(position))?;
            }
            return Ok(FunctionResult::Selected(Some(AnalysisType::Inline(
                ColumnType::Boolean,
            ))));
        }
        unreachable!("only native pattern dispatches enter pattern argument coercion")
    }

    pub(super) fn operator_selection<const N: usize>(
        &mut self,
        operator: crate::type_resolution::BinaryOperatorInput<'_>,
        inputs: &mut [&mut ExpressionType; N],
    ) -> Result<Option<(AnalysisType, Produced<FunctionBinding>)>, SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let types = inputs.each_ref().map(|input| input.ty.as_deref());
        let Some(selected) = operator.select_call(&types, Some(self.routines), &control)? else {
            return Ok(None);
        };
        self.scope.record_routine_dependency(&selected.binding)?;
        for (value, ty) in inputs.iter_mut().zip(selected.arguments.iter()) {
            self.parameters.coerce_unknown(value, ty)?;
        }
        let result = AnalysisType::from_produced(selected.output, &control)?;
        Ok(Some((result, selected.binding)))
    }

    fn coerce_distinct(
        &mut self,
        dispatch: crate::ast::FunctionDispatch,
        original_args: &[ScalarExpr],
        arguments: &mut ObservedFunctionArguments,
    ) -> Result<FunctionResult, SQLError> {
        use crate::ast::FunctionDispatch;
        let [left, right] = &mut arguments.values[..] else {
            return Err(SQLError::Internal(
                "DISTINCT analysis requires two operands".into(),
            ));
        };
        if dispatch == FunctionDispatch::IsDistinct
            && matches!(original_args, [ScalarExpr::Row(_), ScalarExpr::Row(_)])
        {
            self.coerce_row_comparison(BinaryOp::Equal.into(), left, right, true, None)?;
        } else {
            let result = self.binary(BinaryOp::Equal, left, right)?;
            crate::type_resolution::boolean::require_comparison_result(&result, dispatch)?;
        }
        Ok(FunctionResult::Selected(Some(AnalysisType::Inline(
            ColumnType::Boolean,
        ))))
    }

    fn coerce_assignment_arguments(
        &mut self,
        original_args: &[ScalarExpr],
        arguments: &mut ObservedFunctionArguments,
        targets: &[ColumnType],
    ) -> Result<FunctionResult, SQLError> {
        let control = self.scope.control();
        for ((arg, value), target) in original_args.iter().zip(&mut arguments.values).zip(targets) {
            self.parameters.coerce_unknown(value, target)?;
            if value.ty.as_deref().is_some_and(|ty| ty != target) {
                self.parameters.retain_coercion(
                    arg,
                    AnalysisType::from_produced(target.clone_with_control(&control)?, &control)?,
                    crate::ast::CastContext::Assignment,
                )?;
            }
        }
        Ok(FunctionResult::Unselected)
    }

    fn coerce_dispatched_arguments(
        &mut self,
        binding: &FunctionBinding,
        original: &[ScalarExpr],
        arguments: &mut ObservedFunctionArguments,
    ) -> Result<Option<FunctionResult>, SQLError> {
        use crate::ast::FunctionDispatch;
        if let Some(targets) = binding
            .dispatch
            .and_then(FunctionDispatch::assignment_inputs)
        {
            return self
                .coerce_assignment_arguments(original, arguments, targets)
                .map(Some);
        }
        match binding.dispatch {
            Some(dispatch @ (FunctionDispatch::AnyOperator | FunctionDispatch::AllOperator))
                if self.parameters.stored_literal_syntax =>
            {
                self.stored_array_comparison(binding, dispatch, original, arguments)
            }
            Some(dispatch @ (FunctionDispatch::IsDistinct | FunctionDispatch::ValueIsDistinct)) => {
                self.coerce_distinct(dispatch, original, arguments)
                    .map(Some)
            }
            Some(
                dispatch @ (FunctionDispatch::Pattern { .. }
                | FunctionDispatch::PatternEscape { .. }),
            ) => self.coerce_pattern_arguments(dispatch, arguments).map(Some),
            Some(dispatch) if dispatch.is_concatenation() => {
                self.coerce_concatenation_arguments(arguments).map(Some)
            }
            _ => Ok(None),
        }
    }

    pub(super) fn coerce_function_arguments(
        &mut self,
        name: &str,
        binding: Option<&FunctionBinding>,
        original_args: &[ScalarExpr],
        arguments: &mut ObservedFunctionArguments,
        selection: &SelectedFunctionArguments,
    ) -> Result<FunctionResult, SQLError> {
        if let Some(input) = crate::type_resolution::BinaryOperatorInput::call(name, binding) {
            let selection = match &mut arguments.values[..] {
                [argument] => self.operator_selection(input, &mut [argument])?,
                [left, right] => self.operator_selection(input, &mut [left, right])?,
                _ => None,
            };
            if let Some((ty, binding)) = selection {
                return Ok(FunctionResult::Bound(ty, binding));
            }
        }
        // Record the routine only after a competing type conversion has
        // been ruled out. All call forms consume their chosen signature here.
        if let Some(selected) = &selection.overload {
            self.scope.record_routine_dependency(&selected.binding)?;
        }
        if selection.is_runtime_callback() {
            return Ok(FunctionResult::Selected(None));
        }
        let dispatch = binding.and_then(|binding| binding.dispatch);
        if let Some(binding) = binding {
            if let Some(result) =
                self.coerce_dispatched_arguments(binding, original_args, arguments)?
            {
                return Ok(result);
            }
        }
        let types = arguments.types()?;
        if let Some(operator) = crate::type_resolution::OperatorCall::from_dispatch(name, dispatch)?
        {
            return self.coerce_operator_arguments(operator, &types, arguments);
        }
        if let Some(kind) = binding.and_then(FunctionBinding::conditional_expression) {
            if kind == crate::ast::ConditionalExpression::NullIf {
                if let [left, right] = &mut arguments.values[..] {
                    let original = left.ty.clone();
                    let deferred = left.is_deferred() || right.is_deferred();
                    let [selected, _, comparison] =
                        self.binary_types(BinaryOp::Equal, left, right)?;
                    crate::type_resolution::boolean::require_comparison_result(
                        &comparison,
                        crate::ast::FunctionDispatch::Conditional(kind),
                    )?;
                    let result = if deferred || selected == ColumnType::Record && original.is_some()
                    {
                        original
                    } else {
                        Some(selected)
                    };
                    return Ok(FunctionResult::Selected(result));
                }
            } else {
                let result = self.common(
                    crate::type_resolution::CommonTypeContext::conditional(kind)
                        .expect("common-type conditional"),
                    &mut arguments.values,
                )?;
                return Ok(FunctionResult::Selected(result));
            }
            return Ok(FunctionResult::Unselected);
        }
        // FROM sources bypass scalar call normalization. Retain the chosen
        // declaration's coercions here for both execution and stored queries.
        let preserve_fixed_inputs = selection.fixed_parameters.is_some()
            && (self.scope.preserve_syntax_shape
                || self.scope.set_placement == SetPlacement::FromFunction);
        let targets = self.function_argument_targets(name, binding, selection, types)?;
        for (index, value) in arguments.values.iter_mut().enumerate() {
            let position = selection
                .positions
                .as_ref()
                .map_or(index, |positions| positions[index]);
            if let Some(target) = targets.get(position).and_then(Option::as_ref) {
                self.coerce_row_argument(value, target)?;
                if preserve_fixed_inputs {
                    self.retain_fixed_argument_cast(
                        value.ty.as_deref(),
                        original_args.get(index),
                        target,
                    )?;
                }
                self.parameters.coerce_unknown(value, target)?;
            }
        }
        if let Some(ty) = ordered_result_type(selection, arguments)? {
            return Ok(FunctionResult::Selected(Some(ty)));
        }
        Ok(FunctionResult::Unselected)
    }

    /// Stored syntax leaves the executable cast pass out. Preserve both
    /// operand conversions and the operator selected from the original types.
    fn stored_array_comparison(
        &mut self,
        binding: &FunctionBinding,
        dispatch: crate::ast::FunctionDispatch,
        original: &[ScalarExpr],
        arguments: &mut ObservedFunctionArguments,
    ) -> Result<Option<FunctionResult>, SQLError> {
        let owner = self.scope.control().capture();
        let control = owner.control();
        let [left, array, _] = &mut arguments.values[..] else {
            return Ok(None);
        };
        let Some((token, signature)) =
            crate::type_resolution::BinaryOperatorInput::array_signature(
                Some(binding),
                original,
                left.ty.as_deref(),
                array.ty.as_deref(),
                Some(self.routines),
                &control,
            )?
        else {
            return Ok(None);
        };
        let array_target = signature.array_target(
            array
                .ty
                .as_deref()
                .and_then(crate::type_resolution::array_element_type),
            &control,
        )?;
        for ((value, target), expr) in [
            (left, Some(&signature.types[0])),
            (array, array_target.as_deref()),
        ]
        .into_iter()
        .zip(original)
        {
            let Some(target) = target else { continue };
            if crate::type_resolution::keeps_text_operand(expr, target) {
                continue;
            }
            if value.needs_common_cast(expr, target, &control)? {
                self.parameters.retain_input_coercion(
                    expr,
                    AnalysisType::from_produced(target.clone_with_control(&control)?, &control)?,
                )?;
            }
            self.parameters.coerce_unknown(value, target)?;
        }
        Ok(Some(FunctionResult::Bound(
            AnalysisType::Inline(ColumnType::Boolean),
            signature.array_binding(token, dispatch, binding.input_collation, &control)?,
        )))
    }

    fn coerce_operator_arguments(
        &mut self,
        operator: crate::type_resolution::OperatorCall,
        types: &[Option<ColumnType>],
        arguments: &mut ObservedFunctionArguments,
    ) -> Result<FunctionResult, SQLError> {
        let selected = operator.types(types, Some(self.routines), &self.scope.control())?;
        for (value, target) in arguments.values.iter_mut().zip(&selected.arguments) {
            self.parameters.coerce_unknown(value, target)?;
        }
        Ok(FunctionResult::Selected(Some(AnalysisType::from_produced(
            selected.result.clone_with_control(&self.scope.control())?,
            &self.scope.control(),
        )?)))
    }

    fn retain_fixed_argument_cast(
        &mut self,
        original: Option<&ColumnType>,
        argument: Option<&ScalarExpr>,
        target: &ColumnType,
    ) -> Result<(), SQLError> {
        let (Some(original), Some(argument)) = (original, argument) else {
            return Ok(());
        };
        let argument = crate::scalar_call_argument(argument)?.value;
        let control = self.scope.control();
        if crate::type_resolution::fixed_argument_requires_cast_with_control(
            argument,
            Some(original),
            target,
            &control,
        )? {
            self.parameters.retain_input_coercion(
                argument,
                AnalysisType::from_produced(target.clone_with_control(&control)?, &control)?,
            )?;
        }
        Ok(())
    }

    fn coerce_concatenation_arguments(
        &mut self,
        arguments: &mut ObservedFunctionArguments,
    ) -> Result<FunctionResult, SQLError> {
        let types = arguments.types()?;
        let [left, right] = types.as_slice() else {
            return Err(SQLError::Internal("invalid concatenation operands".into()));
        };
        if arguments.values.iter().any(ExpressionType::is_deferred) {
            return Ok(FunctionResult::Selected(None));
        }
        let owner = self.scope.control().capture();
        let control = owner.control();
        let selected =
            crate::type_resolution::concatenation::select(left.as_ref(), right.as_ref(), &control)?;
        for (position, value) in arguments.values.iter_mut().enumerate() {
            self.parameters
                .coerce_unknown(value, selected.argument(position))?;
        }
        let binding = selected.binding(&control)?;
        let result = AnalysisType::from_produced(selected.into_result(&control)?, &control)?;
        Ok(FunctionResult::Bound(result, binding))
    }

    /// Record `PostgreSQL`'s `inputcollid` on the binding the call keeps: its selected overload, its existing binding, or, for a regular-expression function without a registered signature, a built-in selected by name. Type and collation observers also keep the argument metadata they observe.
    pub(super) fn keep_call_selection(
        &mut self,
        expression: &ScalarExpr,
        arguments: &ObservedFunctionArguments,
        input_collation: Option<CollationSelection>,
        selection: SelectedFunctionArguments,
    ) -> Result<Option<Produced<ResolvedFunctionOverload>>, SQLError> {
        let ScalarExpr::Func { name, binding, .. } = expression else {
            unreachable!("function expression");
        };
        let control = self.scope.control();
        let selected = if let Some(selected) = selection.overload {
            let (mut selected, memory) = selected.into_parts();
            selected.binding.input_collation = input_collation;
            arguments.observe_argument(&mut selected.binding, selection.observation);
            // Runtime values cannot recover a selected procedure's polymorphic inputs.
            if binding.is_none()
                && (selected.binding.is_range_predicate_call()
                    || crate::catalog::builtin_routines::AGEFunction::bound(selected.binding.builtin_oid).is_some()
                    || crate::catalog::builtin_routines::JSONFunction::for_call(name,Some(&selected.binding)).and_then(crate::catalog::builtin_routines::JSONFunction::record).is_some()
                    || crate::catalog::builtin_routines::BuiltinRoutineCatalogEntry::type_output_for_call(
                        name, Some(&selected.binding),
                    ).is_some())
            {
                self.parameters.retain_builtin_selection(
                    expression,
                    selected.binding.clone_with_control(&control)?,
                )?;
            }
            Some(control.finish(selected, memory)?)
        } else {
            if binding.is_none()
                && crate::catalog::builtin_routines::binds_input_collation(name, &control)?
                && !selection.is_runtime_callback()
            {
                let selected =
                    FunctionBinding::builtin_by_name_with_control(name, input_collation, &control)?;
                self.parameters
                    .retain_builtin_selection(expression, selected)?;
            }
            None
        };
        self.parameters
            .retain_input_collation(expression, input_collation)?;
        Ok(selected)
    }

    fn function_argument_targets(
        &mut self,
        name: &str,
        binding: Option<&FunctionBinding>,
        selection: &SelectedFunctionArguments,
        types: Produced<Vec<Option<ColumnType>>>,
    ) -> Result<Produced<Vec<Option<ColumnType>>>, SQLError> {
        let control = self.scope.control();
        let mut output = ProductionVec::new(control);
        if let Some(parameters) = selection.fixed_parameters {
            output.reserve(parameters.len())?;
            for declared in parameters {
                let ty = declared
                    .fixed_parameter_cast_target()
                    .map(|ty| ty.clone_with_control(&control))
                    .transpose()?;
                output.push_produced(optional_type(ty, &control)?)?;
            }
            return Ok(output.finish()?);
        }
        if let Some(inputs) = selection.range_input_types(binding) {
            output.reserve(inputs.len())?;
            for &oid in inputs {
                let ty = crate::expr::type_by_oid_with_control(
                    oid,
                    self.routines.enum_labels(),
                    &control,
                )?;
                output.push_produced(optional_type(Some(ty), &control)?)?;
            }
            return Ok(output.finish()?);
        }
        // A range function can already carry the selected overload. Its invocation has the same written-order coercion targets as a freshly selected scalar call.
        let declarations = selection
            .overload
            .as_ref()
            .map(|selected| &selected.binding)
            .or_else(|| {
                binding.filter(|binding| {
                    binding.builtin
                        && binding.dispatch.is_none()
                        && !binding.argument_types.is_empty()
                })
            })
            .map(|selected| {
                selected
                    .invocation
                    .as_deref()
                    .map_or(&selected.argument_types, |call| &call.argument_targets)
            });
        if let Some(declarations) = declarations {
            output.reserve(declarations.len())?;
            for name in declarations {
                let ty = if super::super::ordered_calls::is_polymorphic(name) {
                    None
                } else {
                    Some(resolve_type_name(self.routines, name, &control)?)
                };
                output.push_produced(optional_type(ty, &control)?)?;
            }
            return Ok(output.finish()?);
        }
        if matches!(name, "cypher" | "ag_catalog.cypher") {
            let agtype = resolve_type_name(self.routines, "ag_catalog.agtype", &control)?;
            output.reserve(types.len().min(3))?;
            for ty in [
                const { &ColumnType::Name },
                const { &ColumnType::Text },
                &*agtype,
            ]
            .into_iter()
            .take(types.len())
            {
                output.push_produced(optional_type(
                    Some(ty.clone_with_control(&control)?),
                    &control,
                )?)?;
            }
            return Ok(output.finish()?);
        }
        let declared = if let Some(positions) = &selection.positions {
            output.reserve(types.len())?;
            for destination in 0..types.len() {
                let source = positions
                    .iter()
                    .position(|position| *position == destination);
                let ty = source
                    .and_then(|source| types[source].as_ref())
                    .map(|ty| ty.clone_with_control(&control))
                    .transpose()?;
                output.push_produced(optional_type(ty, &control)?)?;
            }
            output.finish()?
        } else {
            types
        };
        crate::type_resolution::builtin_function_argument_targets_with_control(
            name, &declared, &control,
        )
    }
}

/// Substitute a selected ordered-set declaration from the argument occurrences already observed, after modifier checks and input coercion. The shared routine matcher preserves enum/domain/record identities instead of exposing a pseudo-type as the expression result.
fn ordered_result_type(
    selection: &SelectedFunctionArguments,
    arguments: &ObservedFunctionArguments,
) -> Result<Option<AnalysisType>, SQLError> {
    use crate::type_resolution::{
        match_routine_candidate_with_control, RoutineCallDescriptor, RoutineParameterDescriptor,
        RoutinePolymorphicType, RoutineSignatureProductionError,
    };
    if !matches!(
        selection.kind(),
        Some(Kind::OrderedSet {
            polymorphic: true,
            ..
        })
    ) {
        return Ok(None);
    }
    let Some(selected) = &selection.overload else {
        return Ok(None);
    };
    let Some(result) = RoutinePolymorphicType::from_column_type(&selected.return_type) else {
        return Ok(None);
    };
    let control = arguments.control.control();
    let mut parameters = ProductionVec::new(control);
    parameters.reserve(selected.binding.argument_types.len())?;
    for name in &selected.binding.argument_types {
        let (type_name, memory) = control.copy_text(name)?.into_parts();
        parameters.push_produced(control.finish(
            RoutineParameterDescriptor {
                name: None,
                type_name,
                column_type: None,
                has_default: false,
                default_type: None,
                variadic: false,
            },
            memory,
        )?)?;
    }
    let parameters = parameters.finish()?;
    let types = arguments.types()?;
    let matched = match_routine_candidate_with_control(
        &parameters,
        RoutineCallDescriptor {
            argument_names: &arguments.names,
            argument_types: &types,
            explicit_variadic: arguments.variadic,
        },
        &control,
    )
    .map_err(|error| match error {
        RoutineSignatureProductionError::Production(error) => error,
        RoutineSignatureProductionError::Signature(error) => SQLError::Internal(format!(
            "selected ordered-set signature cannot resolve its result: {:?}",
            &*error
        )),
    })?
    .ok_or_else(|| {
        SQLError::Internal("selected ordered-set signature no longer matches its arguments".into())
    })?;
    let result = matched
        .substitutions
        .substitute_with_control(result, &control)?
        .ok_or_else(|| {
            SQLError::Internal("selected ordered-set result type remains polymorphic".into())
        })?;
    Ok(Some(AnalysisType::from_produced(result, &control)?))
}

/// Ordered and FILTER expressions are visited independently of a call's result collation.
impl<I: LiteralInput, C: SchemaContext> Preparation<'_, I, C> {
    pub(super) fn function_modifier_collations(
        &mut self,
        orders: &[crate::ScalarOrder],
        filter: Option<&ScalarExpr>,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<ObservedFunctionModifiers, SQLError> {
        let mut selected = Derivation::None;
        let owner = self.scope.control().capture();
        let control = owner.control();
        let mut order_types = AnalysisVec::new(&control);
        order_types.reserve(orders.len(), &control)?;
        for order in orders {
            let value = self.expression(&order.expr, input, subqueries)?;
            selected = selected.combine(value.derivation.key().error_only());
            order_types.push(value.ty, &control)?;
        }
        if let Some(filter) = filter {
            let filter = self.in_placement(SetPlacement::Filter, |analysis| {
                analysis.boolean_expression(filter, input, subqueries, "FILTER")
            })?;
            selected = selected.combine(filter.derivation.error_only());
        }
        Ok(ObservedFunctionModifiers {
            diagnostics: selected,
            order_types,
        })
    }

    pub(super) fn observed_call_type(
        &mut self,
        expression: &ScalarExpr,
        arguments: &ObservedFunctionArguments,
        modifiers: &ObservedFunctionModifiers,
        input: &RowSchema,
        subqueries: &[QueryPlan],
    ) -> Result<Option<AnalysisType>, SQLError> {
        let (args, orders, filter) = match expression {
            ScalarExpr::Func {
                binding,
                args,
                order_by,
                filter,
                ..
            } => {
                if binding.as_ref().and_then(|binding| binding.dispatch)
                    == Some(crate::ast::FunctionDispatch::FieldSelect)
                {
                    return self.known_type(expression, input, subqueries);
                }
                (args.as_slice(), order_by.as_slice(), filter.as_deref())
            }
            ScalarExpr::WindowCall { args, filter, .. } => {
                (args.as_slice(), &[][..], filter.as_deref())
            }
            _ => return Err(SQLError::Internal("expected analyzed function call".into())),
        };
        let owner = self.scope.control().capture();
        let control = owner.control();
        let call_arguments = crate::ir::scalar_call_arguments_with_control(args, &control)?;
        let observations = call_arguments
            .iter()
            .zip(&arguments.values)
            .map(|(argument, value)| (argument.value, value.ty.as_deref()))
            .chain(orders.iter().enumerate().map(|(position, order)| {
                let ty = arguments
                    .values
                    .get(args.len() + position)
                    .map(|value| value.ty.as_deref())
                    .unwrap_or_else(|| modifiers.order_types[position].as_deref());
                (&order.expr, ty)
            }))
            .chain(filter.map(|filter| (filter, Some(const { &ColumnType::Boolean }))));
        let inputs = crate::type_resolution::CallInputTypes::new_with_control(
            input,
            observations,
            &control,
        )?;
        let parameters = self.parameters.values()?;
        if self.scope.validate_references {
            super::super::analysis::validate_call(
                self.routines,
                expression,
                &*inputs,
                &parameters,
                self.routines,
            )?;
        }
        crate::type_resolution::call_type_from_observations_with_control(
            expression,
            &inputs,
            &parameters,
            self.routines,
            &control,
        )?
        .map(|ty| AnalysisType::from_produced(ty, &control))
        .transpose()
    }
}

pub(super) fn collated_result(
    ty: Option<AnalysisType>,
    values: &[ExpressionType],
    binding: Option<&FunctionBinding>,
    additional: Derivation,
) -> ExpressionType {
    let mut value = ExpressionType::combined_owned(ty, values);
    if matches!(
        binding.and_then(|binding| binding.dispatch),
        Some(crate::ast::FunctionDispatch::IsDistinct)
    ) {
        if let [left, right] = values {
            value.derivation = ExpressionType::comparison(left, right);
        }
    }
    value.derivation = value.derivation.combine(additional);
    value
}

fn optional_type(
    ty: Option<Produced<ColumnType>>,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Produced<Option<ColumnType>>, SQLError> {
    let (ty, memory) = ty.map_or((None, control.empty_reservation()), |ty| {
        let (ty, memory) = ty.into_parts();
        (Some(ty), memory)
    });
    Ok(control.finish(ty, memory)?)
}
fn resolve_type_name(
    resolver: &dyn crate::FunctionTypeResolver,
    name: &str,
    control: &uqa_core::memory::ProductionControl<'_>,
) -> Result<Produced<ColumnType>, SQLError> {
    resolver
        .resolve_type_name_with_control(name, control)?
        .map_or_else(|| ColumnType::from_sql_name_with_control(name, control), Ok)
}
