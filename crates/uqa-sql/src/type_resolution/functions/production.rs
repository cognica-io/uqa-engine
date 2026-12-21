//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Built-in result inference retains type buffers and selected payloads under its caller's control.

mod aggregates;
mod nullif;
mod windows;
use aggregates::min_max_result_type;
pub(in crate::type_resolution) use windows::window_call_type;

use super::super::common::{base_type, numeric_type};
use super::super::{
    array_transform,
    call::{infer_with_control, InferType},
    containment, fixed_builtin, range, FunctionTypeResolver,
};
use super::named_argument_value;
use super::FunctionTypeCall;
use crate::{
    ast::{BinaryOp, ColumnType, FunctionBinding, FunctionDispatch},
    SQLError, SQLParam, ScalarExpr,
};
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionVec},
    Value,
};

fn inline(
    ty: ColumnType,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    Ok(Some(control.finish(ty, control.empty_reservation())?))
}

fn optional_inline(
    ty: Option<ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    ty.map(|ty| {
        control
            .finish(ty, control.empty_reservation())
            .map_err(Into::into)
    })
    .transpose()
}

fn copy(
    ty: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    ty.map(|ty| ty.clone_with_control(control).map_err(Into::into))
        .transpose()
}

fn array(
    ty: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    ty.map(|ty| {
        ColumnType::array_with_control(ty.clone_with_control(control)?, control).map_err(Into::into)
    })
    .transpose()
}

impl crate::catalog::builtin_routines::ArrayResult {
    pub(crate) fn resolve(
        self,
        input: Option<&ColumnType>,
        control: &ProductionControl<'_>,
    ) -> Result<Option<Produced<ColumnType>>, SQLError> {
        if matches!(
            input,
            None | Some(ColumnType::Pseudo(
                crate::ast::ExpressionPseudoType::Unknown
            ))
        ) {
            return Err(crate::type_resolution::common::polymorphic_unknown());
        }
        match self {
            Self::Input | Self::Sample => copy(input, control),
            Self::Element => array(input, control),
        }
    }
}

fn array_element_type(
    ty: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    copy(
        ty.and_then(crate::type_resolution::array_element_type),
        control,
    )
}

fn push_type(
    output: &mut ProductionVec<'_, Option<ColumnType>>,
    ty: Option<Produced<ColumnType>>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    let value = match ty {
        Some(ty) => {
            let (ty, memory) = ty.into_parts();
            control.finish(Some(ty), memory)?
        }
        None => control.finish(None, control.empty_reservation())?,
    };
    Ok(output.push_produced(value)?)
}

fn infer_types<'a>(
    expressions: impl Iterator<Item = &'a ScalarExpr>,
    infer: &mut InferType<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<Option<ColumnType>>>, SQLError> {
    let mut output = ProductionVec::new(*control);
    output.reserve(expressions.size_hint().0)?;
    for expression in expressions {
        push_type(
            &mut output,
            infer_with_control(expression, infer, control)?,
            control,
        )?;
    }
    Ok(output.finish()?)
}

fn numeric_operands(
    binding: &FunctionBinding,
    args: &[ScalarExpr],
    infer: &mut InferType<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<Option<ColumnType>>>, SQLError> {
    let mut output = ProductionVec::new(*control);
    if binding.argument_types.is_empty() {
        output.reserve(args.len())?;
        for argument in args {
            let ty = if matches!(argument, ScalarExpr::Literal(Value::Str(_) | Value::Null)) {
                None
            } else {
                infer_with_control(argument, infer, control)?
            };
            push_type(&mut output, ty, control)?;
        }
    } else {
        output.reserve(binding.argument_types.len())?;
        for name in &binding.argument_types {
            push_type(
                &mut output,
                Some(ColumnType::from_sql_name_with_control(name, control)?),
                control,
            )?;
        }
    }
    Ok(output.finish()?)
}

fn fixed_type(
    call: FunctionTypeCall<'_>,
    types: &[Option<ColumnType>],
    explicit: bool,
    params: &[SQLParam],
    resolver: Option<&dyn FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let FunctionTypeCall {
        name,
        binding,
        args,
    } = call;
    let mut names = ProductionVec::new(*control);
    names.reserve(args.len())?;
    let mut effective = ProductionVec::new(*control);
    effective.reserve(args.len())?;
    for (argument, ty) in args.iter().zip(types) {
        let argument = crate::scalar_call_argument(argument)?;
        let name = match argument.name {
            Some(name) => {
                let (name, memory) = control.copy_text(name)?.into_parts();
                control.finish(Some(name), memory)?
            }
            None => control.finish(None, control.empty_reservation())?,
        };
        names.push_produced(name)?;
        let ty = super::super::common::effective_overload_argument_type_ref_with_params(
            argument.value,
            ty.as_ref(),
            params,
        );
        push_type(&mut effective, copy(ty, control)?, control)?;
    }
    let names = names.finish()?;
    let effective = effective.finish()?;
    if resolver.is_none() {
        fixed_builtin::resolve_return_type_with_control(
            name, binding, &names, &effective, explicit, control,
        )
        .map(Some)
    } else {
        let selected = fixed_builtin::resolve_overload_with_control(
            name, binding, &names, &effective, explicit, resolver, control,
        )?;
        selected
            .return_type
            .clone_with_control(control)
            .map(Some)
            .map_err(Into::into)
    }
}

fn array_type(
    call: FunctionTypeCall<'_>,
    types: &[Option<ColumnType>],
    explicit: bool,
    params: &[SQLParam],
    resolver: Option<&dyn FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let FunctionTypeCall {
        name,
        binding,
        args,
    } = call;
    let types =
        array_transform::argument_types_with_parameters(name, args, types, params, control)?;
    array_transform::resolve_type_with_resolver_and_control(
        name, binding, args, &types, explicit, resolver, control,
    )
}

fn extension_type(
    resolver: Option<&dyn FunctionTypeResolver>,
    call: FunctionTypeCall<'_>,
    resolved_types: &[Option<ColumnType>],
    explicit_variadic: bool,
    params: &[SQLParam],
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let FunctionTypeCall {
        name,
        binding,
        args,
    } = call;
    let mut names = ProductionVec::new(*control);
    let mut types = ProductionVec::new(*control);
    names.reserve(args.len())?;
    types.reserve(args.len())?;
    for (argument, ty) in args.iter().zip(resolved_types) {
        let argument = crate::scalar_call_argument(argument)?;
        let name = argument
            .name
            .map(|name| control.copy_text(name))
            .transpose()?;
        let (name, memory) = name.map_or((None, control.empty_reservation()), |name| {
            let (name, memory) = name.into_parts();
            (Some(name), memory)
        });
        names.push_produced(control.finish(name, memory)?)?;
        let ty = super::super::common::effective_overload_argument_type_ref_with_params(
            argument.value,
            ty.as_ref(),
            params,
        );
        push_type(&mut types, copy(ty, control)?, control)?;
    }
    let names = names.finish()?;
    let types = types.finish()?;
    let call = crate::type_resolution::RoutineCallDescriptor {
        argument_names: &names,
        argument_types: &types,
        explicit_variadic,
    };
    if crate::catalog::builtin_routines::AGEFunction::resolve(name, binding, args.len()).is_some() {
        if let Some(selected) = call.resolve_catalog_scalar(name, binding, resolver, control)? {
            return copy(Some(&selected.return_type), control);
        }
    }
    let Some(resolver) = resolver else {
        return Ok(None);
    };
    resolver.resolve_function_type_with_control(
        name,
        binding,
        &names,
        &types,
        explicit_variadic,
        control,
    )
}

fn common_argument_type(
    context: crate::type_resolution::CommonTypeContext,
    args: &[ScalarExpr],
    types: &[Option<ColumnType>],
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let inputs = args.iter().zip(types).filter_map(|(argument, ty)| {
        let argument = named_argument_value(argument);
        if super::super::is_unknown_literal(argument) {
            Some(None)
        } else if ty.is_some() || super::super::common::unknown_input(argument) {
            Some(ty.as_ref())
        } else {
            None
        }
    });
    let result =
        super::super::common::select_common_input_type_in_with_control(context, inputs, control)?;
    super::super::common::read_unknown_literals_with_control(
        args.iter().map(named_argument_value),
        &result,
        control,
    )?;
    Ok(Some(result))
}

fn concat_type(
    left: Option<&ColumnType>,
    right: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    super::super::concatenation::select(left, right, control)?
        .into_result(control)
        .map(Some)
}

fn aggregate_result_type(
    operation: crate::catalog::aggregates::AggregateOperation,
    name: &str,
    binding: Option<&FunctionBinding>,
    first: Option<&ColumnType>,
    effective: Option<&ColumnType>,
    ordered: Option<&ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    use crate::catalog::aggregates::AggregateOperation as Op;
    match operation {
        Op::Count => inline(ColumnType::BigInteger, control),
        Op::Sum => single_argument_aggregate_type(name, effective, aggregate_sum_type, control),
        Op::Average => {
            single_argument_aggregate_type(name, effective, aggregate_average_type, control)
        }
        Op::StandardDeviation
        | Op::SampleStandardDeviation
        | Op::PopulationStandardDeviation
        | Op::Variance
        | Op::SampleVariance
        | Op::PopulationVariance => {
            single_argument_aggregate_type(name, effective, aggregate_statistic_type, control)
        }
        // An enum domain cannot bind to the polymorphic enum signature.
        Op::Minimum | Op::Maximum => {
            let argument = match first {
                Some(ColumnType::Domain { base, .. })
                    if matches!(base_type(base), ColumnType::Enum(_)) =>
                {
                    None
                }
                _ => min_max_result_type(name, binding, first, control)?,
            };
            argument.map(Some).ok_or_else(|| {
                super::super::function_resolution_error(
                    "42883",
                    name,
                    &[None],
                    &[first.cloned()],
                    "does not exist",
                )
            })
        }
        Op::Mode | Op::DiscretePercentile => copy(ordered, control),
        Op::ContinuousPercentile => optional_inline(
            ordered.map(|ty| match base_type(ty) {
                ColumnType::Interval => ColumnType::Interval,
                _ => ColumnType::DoublePrecision,
            }),
            control,
        ),
        Op::ArrayAggregate => array(first, control),
        Op::StringAggregate => optional_inline(
            first.map(|ty| {
                if matches!(ty, ColumnType::Bytea) {
                    ColumnType::Bytea
                } else {
                    ColumnType::Text
                }
            }),
            control,
        ),
        Op::JSONAggregate | Op::JSONObjectAggregate => inline(ColumnType::JSON, control),
        Op::JSONBAggregate | Op::JSONBObjectAggregate => inline(ColumnType::JSONB, control),
        Op::BoolAnd | Op::BoolOr | Op::Every => single_argument_aggregate_type(
            name,
            effective,
            |ty| matches!(base_type(ty), ColumnType::Boolean).then_some(ColumnType::Boolean),
            control,
        ),
    }
}

fn aggregate_sum_type(ty: &ColumnType) -> Option<ColumnType> {
    Some(match base_type(ty) {
        ColumnType::SmallInteger | ColumnType::Integer => ColumnType::BigInteger,
        ColumnType::BigInteger | ColumnType::Numeric { .. } => numeric_type(),
        ColumnType::Real => ColumnType::Real,
        ColumnType::DoublePrecision => ColumnType::DoublePrecision,
        ColumnType::Interval => ColumnType::Interval,
        _ => return None,
    })
}

fn aggregate_average_type(ty: &ColumnType) -> Option<ColumnType> {
    match base_type(ty) {
        ColumnType::Interval => Some(ColumnType::Interval),
        other => aggregate_statistic_type(other),
    }
}

/// `stddev`, `variance` and their variants, which take the numeric types only.
fn aggregate_statistic_type(ty: &ColumnType) -> Option<ColumnType> {
    Some(match base_type(ty) {
        ColumnType::SmallInteger
        | ColumnType::Integer
        | ColumnType::BigInteger
        | ColumnType::Numeric { .. } => numeric_type(),
        ColumnType::Real | ColumnType::DoublePrecision => ColumnType::DoublePrecision,
        _ => return None,
    })
}

/// The result type of a single-argument aggregate's overload for its argument type, `None` for an `unknown` argument. A known argument type that no overload takes fails as function resolution does.
fn single_argument_aggregate_type(
    name: &str,
    argument: Option<&ColumnType>,
    result_type: fn(&ColumnType) -> Option<ColumnType>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    match argument {
        None => Ok(None),
        Some(argument) => match result_type(argument) {
            Some(result) => inline(result, control),
            None => Err(super::super::function_resolution_error(
                "42883",
                name,
                &[None],
                std::slice::from_ref(&Some(argument.clone())),
                "does not exist",
            )),
        },
    }
}

fn numeric_unary_result_type(ty: &ColumnType) -> ColumnType {
    if matches!(base_type(ty), ColumnType::Numeric { .. }) {
        numeric_type()
    } else {
        ColumnType::DoublePrecision
    }
}

fn numeric_transcendental_type(
    args: &[ScalarExpr],
    types: &[Option<ColumnType>],
) -> Option<ColumnType> {
    let mut saw_argument = false;
    for ty in types.iter().flatten() {
        saw_argument = true;
        if !matches!(base_type(ty), ColumnType::Numeric { .. }) {
            return Some(ColumnType::DoublePrecision);
        }
    }
    if saw_argument {
        Some(numeric_type())
    } else if args.is_empty() {
        None
    } else {
        Some(ColumnType::DoublePrecision)
    }
}

fn declared_operator_result(
    name: &str,
    binding: Option<&crate::ast::FunctionBinding>,
    args: &[ScalarExpr],
    resolver: Option<&dyn FunctionTypeResolver>,
    infer: &mut InferType<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    if let Some(input) = crate::type_resolution::BinaryOperatorInput::call(name, binding) {
        if binding.is_some_and(FunctionBinding::needs_operator_selection)
            || resolver
                .and_then(|r| r.enum_labels())
                .is_some_and(|catalog| catalog.value_has_operators())
        {
            let types = numeric_operands(binding.expect("operator input"), args, infer, control)?;
            let selected = match types.as_slice() {
                [one] => input.select_call(&[one.as_ref()], resolver, control)?,
                [one, two] => {
                    input.select_call(&[one.as_ref(), two.as_ref()], resolver, control)?
                }
                _ => None,
            };
            if let Some(selected) = selected {
                return Ok(Some(selected.output));
            }
        }
    }
    Ok(None)
}

#[expect(
    clippy::too_many_lines,
    reason = "type resolution preserves candidate order and ambiguity diagnostics atomically"
)]
pub(in crate::type_resolution) fn builtin_function_type_with_control(
    call: FunctionTypeCall<'_>,
    order_by: &[crate::ScalarOrder],
    params: &[SQLParam],
    resolver: Option<&dyn FunctionTypeResolver>,
    infer: &mut InferType<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    let FunctionTypeCall {
        name,
        binding,
        args,
    } = call;
    control.check()?;
    if let Some(value) = binding.and_then(FunctionBinding::sql_value) {
        return inline(value.ty(), control);
    }
    if let Some(binding) =
        binding.filter(|binding| matches!(binding.dispatch, Some(FunctionDispatch::TypeOf { .. })))
    {
        if let Some(error) = &binding.resolution_error {
            return Err(error.sql_error());
        }
        // Analysis fixed this result type; runtime callers need no catalog to re-infer its retained operand.
        return inline(ColumnType::Regtype, control);
    }
    if let Some(output) = declared_operator_result(name, binding, args, resolver, infer, control)? {
        return Ok(Some(output));
    }
    if let Some(operator) = crate::type_resolution::OperatorCall::from_dispatch(
        name,
        binding.and_then(|binding| binding.dispatch),
    )? {
        let binding = binding.expect("structural operator");
        if let Some(error) = &binding.resolution_error {
            return Err(error.sql_error());
        }
        let operand_types = numeric_operands(binding, args, infer, control)?;
        let selected = operator.types(&operand_types, resolver, control)?;
        return copy(Some(&selected.result), control);
    }

    let original_name = name;
    let folded = crate::semantics::lowercase_function_name_with_control(name, control)?;
    let name = crate::semantics::native_routine_candidate(&folded);
    if binding.is_none()
        && resolver
            .map(|resolver| resolver.has_untyped_function_with_control(original_name, control))
            .transpose()?
            .unwrap_or(false)
    {
        return Ok(None);
    }
    if let Some(function) =
        crate::catalog::builtin_routines::UnicodeFunction::for_call(original_name, binding)
    {
        let oid = u32::try_from(function.entry.return_type).expect("Unicode procedure type OID");
        return copy(
            crate::catalog::type_metadata::builtin_scalar_type(oid),
            control,
        );
    }
    let age =
        crate::catalog::builtin_routines::AGEFunction::resolve(original_name, binding, args.len())
            .is_some();
    let json = crate::catalog::builtin_routines::JSONFunction::for_call(original_name, binding);
    if let Some([ty]) = json.map(|function| function.columns()) {
        return copy(Some(ty), control);
    }
    let record = json.filter(|f| f.returns_record());
    let aggregate = crate::catalog::aggregates::AggregateOperation::resolve(original_name, binding);
    if aggregate.is_none()
        && name.contains('.')
        && !age
        && resolver.is_none()
        && record.is_none()
        && binding.and_then(|binding| binding.dispatch).is_none()
    {
        return Ok(None);
    }
    let call_arguments = crate::ir::scalar_call_arguments_with_control(args, control)?;
    let explicit_variadic = call_arguments
        .iter()
        .any(|argument| argument.explicit_variadic);
    let argument_types = infer_types(
        call_arguments.iter().map(|argument| argument.value),
        infer,
        control,
    )?;
    if let Some(function) = record {
        let base = binding
            .and_then(|binding| function.base_argument(binding))
            .and_then(|index| argument_types.get(index))
            .and_then(Option::as_ref);
        return copy(Some(base.unwrap_or(&ColumnType::Record)), control);
    }
    if aggregate.is_none()
        && (age
            || name.contains('.')
            || (resolver.is_some() && binding.is_some_and(|binding| !binding.builtin)))
        && binding.and_then(|binding| binding.dispatch).is_none()
    {
        return extension_type(
            resolver,
            FunctionTypeCall {
                name: original_name,
                binding,
                args,
            },
            &argument_types,
            explicit_variadic,
            params,
            control,
        );
    }
    if super::super::json_path::is_candidate(original_name, binding) {
        return super::super::json_path::resolve_type(
            FunctionTypeCall {
                name: original_name,
                binding,
                args,
            },
            &call_arguments,
            &argument_types,
            params,
            resolver,
            control,
        );
    }
    let ordered_argument_types =
        infer_types(order_by.iter().map(|order| &order.expr), infer, control)?;
    let argument = |position: usize| argument_types.get(position).and_then(Option::as_ref);
    // `unknown` literals and untyped parameters keep their parser identity for polymorphic selection.
    let mut effective_types = ProductionVec::new(*control);
    effective_types.reserve(call_arguments.len())?;
    for (argument, ty) in call_arguments.iter().zip(argument_types.iter()) {
        effective_types.push_copy(
            super::super::common::effective_overload_argument_type_ref_with_params(
                argument.value,
                ty.as_ref(),
                params,
            ),
        )?;
    }
    let effective_types = effective_types.finish()?;
    let effective = |position: usize| effective_types.get(position).copied().flatten();
    super::signatures::validate_variadic_prefix(original_name, args, &effective_types)?;
    if let Some(operation) = aggregate {
        return aggregate_result_type(
            operation,
            original_name,
            binding,
            argument(0),
            effective(0),
            ordered_argument_types.first().and_then(Option::as_ref),
            control,
        );
    }
    // An explicit VARIADIC argument of a `VARIADIC "any"` built-in must be an array.
    if explicit_variadic && crate::expr::variadic_any::is_variadic_any(name) {
        if let Some(last) = effective_types.len().checked_sub(1).and_then(effective) {
            if super::super::array_element_type(last).is_none() {
                return Err(crate::expr::variadic_any::not_an_array());
            }
        }
    }
    if args.len() == 1
        && crate::catalog::builtin_routines::BuiltinRoutineCatalogEntry::type_output_for_call(
            original_name,
            binding,
        )
        .is_some()
    {
        return inline(
            ColumnType::Pseudo(crate::ast::ExpressionPseudoType::CString),
            control,
        );
    }
    if let Some(sequence) =
        crate::catalog::builtin_routines::SequenceFunction::for_call(original_name, binding)
    {
        if let Some(entry) = sequence.signature(args.len()) {
            let oid = u32::try_from(entry.return_type).expect("sequence result type OID");
            return copy(
                crate::catalog::type_metadata::builtin_scalar_type(oid),
                control,
            );
        }
    }

    let first = || argument(0);
    if let Some(window) = crate::semantics::windows::BuiltinWindowFunction::from_dispatch_name(name)
    {
        return windows::result_type(window, first(), control);
    }
    let dispatch = match binding {
        Some(binding) => binding.dispatch,
        None => crate::ast::ConditionalExpression::from_name(original_name)
            .map(FunctionDispatch::Conditional),
    };
    if let Some(dispatch) = dispatch {
        match dispatch {
            FunctionDispatch::TextOutput(_) | FunctionDispatch::IndexBuildPhaseName => {
                return inline(ColumnType::Text, control)
            }
            FunctionDispatch::ObjectPrivilege(_) => return inline(ColumnType::Boolean, control),
            FunctionDispatch::OperatorProcedure(oid) => {
                let selected = crate::catalog::operators::procedure(oid)
                    .ok_or_else(|| SQLError::Internal("missing operator procedure".into()))?;
                return selected.result_type(
                    binding.expect("procedure dispatch"),
                    resolver.and_then(|resolver| resolver.enum_labels()),
                    control,
                );
            }
            FunctionDispatch::Backend(function) => {
                let oid = u32::try_from(function.entry().return_type).expect("bootstrap type OID");
                return crate::catalog::type_metadata::builtin_routine_type_with_control(
                    oid, control,
                );
            }
            FunctionDispatch::BinaryCast(key) | FunctionDispatch::InputOutputCast(key) => {
                return crate::expr::type_by_oid_with_control(
                    key.target.get(),
                    resolver.and_then(|resolver| resolver.enum_labels()),
                    control,
                )
                .map(Some);
            }
            FunctionDispatch::TypeSupport {
                operation,
                type_oid,
            } => {
                return copy(Some(operation.result_type(type_oid)?), control);
            }
            FunctionDispatch::Conditional(kind) => {
                return match crate::type_resolution::CommonTypeContext::conditional(kind) {
                    Some(context) => common_argument_type(context, args, &argument_types, control),
                    None => {
                        if binding.and_then(FunctionBinding::operator_oid).is_some() {
                            copy(first(), control)
                        } else {
                            nullif::result_type(
                                first(),
                                &call_arguments,
                                &effective_types,
                                resolver,
                                control,
                            )
                        }
                    }
                };
            }
            FunctionDispatch::MergeAction => return inline(ColumnType::Text, control),
            FunctionDispatch::NumericOperator(_) | FunctionDispatch::CatalogBinary => {
                unreachable!("operator signature handled above")
            }
            FunctionDispatch::Pattern { operator, .. } => {
                super::super::pattern::select(operator, &effective_types, control)?;
                return inline(ColumnType::Boolean, control);
            }
            FunctionDispatch::PatternEscape { similar } => {
                return super::super::pattern::select_escape(similar, &effective_types, control)
                    .map(Some);
            }
            FunctionDispatch::CollationFor { .. } => return inline(ColumnType::Text, control),
            FunctionDispatch::TypeOf { .. } => unreachable!("type observer handled above"),
            FunctionDispatch::Collate { oid } => {
                let [_, ScalarExpr::Literal(Value::Str(name))] = args else {
                    return Err(SQLError::Internal("invalid COLLATE expression".into()));
                };
                crate::catalog::collations::expression::select_with_control(
                    name,
                    oid,
                    effective(0),
                    resolver,
                    control,
                )?;
                return copy(first(), control);
            }
            FunctionDispatch::Concat { .. }
            | FunctionDispatch::ArrayConcat
            | FunctionDispatch::ArrayAppend
            | FunctionDispatch::ArrayPrepend => {
                return concat_type(effective(0), effective(1), control);
            }
            FunctionDispatch::JSONExtractPath { .. } | FunctionDispatch::JSONExtract { .. } => {
                return super::super::json_path::dispatch_type(dispatch, &effective_types, control);
            }
            FunctionDispatch::NamedArgument | FunctionDispatch::VariadicArgument => {
                return copy(first(), control);
            }
            FunctionDispatch::ArraySubscripts | FunctionDispatch::Subscript => {
                return array_element_type(first(), control);
            }
            // Scalar inference types field selections with the row schema before builtin dispatch; without it, a field has the base value's composite attribute type.
            FunctionDispatch::FieldSelect => {
                if let Some(field) = binding.and_then(|binding| binding.composite_field()) {
                    return copy(Some(&field.result_type), control);
                }
                let field = match args.get(1) {
                    Some(ScalarExpr::Literal(Value::Str(field))) => field,
                    _ => {
                        return Err(SQLError::Internal(
                            "field selection takes an expression and a field name".into(),
                        ))
                    }
                };
                if let Some(ScalarExpr::Row(items)) = args.first() {
                    let position =
                        super::super::field_selection::anonymous_field_position(field, items.len())
                            .ok_or_else(|| {
                                super::super::field_selection::undefined_record_field(field)
                            })?;
                    let mut selected = None;
                    for (index, item) in items.iter().enumerate() {
                        let ty = infer_with_control(item, infer, control)?;
                        if index == position {
                            selected = ty;
                        }
                    }
                    return Ok(selected);
                }
                if let Some(literal) = args.first().and_then(|base| {
                    super::super::field_selection::constant_field_type_with_control(
                        base, field, control,
                    )
                }) {
                    return literal;
                }
                return super::super::field_selection::value_field_type_with_control(
                    first(),
                    field,
                    resolver,
                    control,
                );
            }
            FunctionDispatch::ArraySlices | FunctionDispatch::ArraySlicesWithBounds(_) => {
                return match first().map(base_type) {
                    Some(ty @ (ColumnType::Int2Vector | ColumnType::OidVector)) => {
                        array(crate::type_resolution::array_element_type(ty), control)
                    }
                    input => copy(input, control),
                };
            }
            FunctionDispatch::Slice | FunctionDispatch::AssignmentStore => {
                return copy(first(), control)
            }
            FunctionDispatch::AnyOperator | FunctionDispatch::AllOperator => {
                // The operator compares with the array's element type; an `unknown` array literal stays unknown until the operator selects its type.
                let element = match effective(1).map(base_type) {
                    None => None,
                    Some(ty) if super::super::array_element_type(ty).is_some() => {
                        super::super::array_element_type(ty)
                    }
                    Some(_) => {
                        return Err(SQLError::Routine {
                            sqlstate: "42809".into(),
                            message: "op ANY/ALL (array) requires array on right side".into(),
                        })
                    }
                };
                if binding.and_then(FunctionBinding::operator_oid).is_none() {
                    if let Some(ScalarExpr::Literal(Value::Str(token))) = args.get(2) {
                        crate::type_resolution::BinaryOperatorInput::quantified(
                            token,
                            effective(0),
                            element,
                            resolver,
                            control,
                        )?;
                    }
                }
                return inline(ColumnType::Boolean, control);
            }
            FunctionDispatch::ValueNullTest { .. }
            | FunctionDispatch::DistinctNot
            | FunctionDispatch::RowDistinct => return inline(ColumnType::Boolean, control),
            FunctionDispatch::BooleanTest(test) => {
                super::super::boolean::require_argument_type(effective(0), test.label(), resolver)?;
                return inline(ColumnType::Boolean, control);
            }
            FunctionDispatch::IsDistinct | FunctionDispatch::ValueIsDistinct => {
                if binding.and_then(FunctionBinding::operator_oid).is_none() {
                    crate::type_resolution::BinaryOperatorInput::from(BinaryOp::Equal).types(
                        effective(0),
                        effective(1),
                        resolver,
                        control,
                    )?;
                }
                return inline(ColumnType::Boolean, control);
            }
            FunctionDispatch::BetweenSymmetric => {
                let value = effective(0);
                for bound in [effective(1), effective(2)] {
                    super::super::operators::binary_result_type_with_control(
                        BinaryOp::GreaterEqual,
                        value,
                        bound,
                        control,
                    )?;
                }
                return inline(ColumnType::Boolean, control);
            }
            FunctionDispatch::CatalogRecord(_)
            | FunctionDispatch::ModelReport(_)
            | FunctionDispatch::ToBinInt4
            | FunctionDispatch::ToBinInt8
            | FunctionDispatch::ToHexInt4
            | FunctionDispatch::ToHexInt8
            | FunctionDispatch::ToOctInt4
            | FunctionDispatch::ToOctInt8
            | FunctionDispatch::RandomInt4Range
            | FunctionDispatch::RandomInt8Range
            | FunctionDispatch::RandomNumericRange
            | FunctionDispatch::RegexSubstring
            | FunctionDispatch::SimilarSubstring
            | FunctionDispatch::ArraySortJSON
            | FunctionDispatch::Range { .. }
            | FunctionDispatch::DeclaredRange { .. }
            | FunctionDispatch::Enum { .. } => {}
        }
    }
    if let Some(operation) = crate::catalog::operators::CollectionOperator::from_call(name, binding)
    {
        return containment::resolve_operator_type_with_control(
            operation,
            args,
            &argument_types,
            resolver,
            control,
        );
    }
    if let Some(ty) = range::declared_result(name, binding, &argument_types, resolver, control)? {
        return Ok(Some(ty));
    }
    if let Some(ty) = range::function_type(name, binding, &argument_types) {
        return inline(ty, control);
    }
    if let Some(ty) =
        super::super::enums::function_type_with_control(name, binding, &effective_types, control)?
    {
        return Ok(Some(ty));
    }
    if fixed_builtin::is_function(name) {
        return fixed_type(
            FunctionTypeCall {
                name: original_name,
                binding,
                args,
            },
            &argument_types,
            explicit_variadic,
            params,
            resolver,
            control,
        );
    }
    use crate::catalog::builtin_routines::ValueOutput;
    match ValueOutput::for_call(original_name, binding) {
        Some(ValueOutput::JSON(operation)) => {
            super::signatures::validate_json_output(
                operation,
                original_name,
                args,
                &effective_types,
            )?;
            return inline(
                if operation.binary() {
                    ColumnType::JSONB
                } else {
                    ColumnType::JSON
                },
                control,
            );
        }
        Some(output @ (ValueOutput::Quote(_) | ValueOutput::ArrayToString)) => {
            super::signatures::validate_text_output(output, original_name, args, &effective_types)?;
            return inline(ColumnType::Text, control);
        }
        _ => {}
    }
    if let Some(operation) =
        crate::catalog::builtin_routines::NullCount::for_call(original_name, binding)
    {
        let oid = u32::try_from(operation.signature().return_type).expect("procedure result OID");
        return crate::catalog::type_metadata::builtin_routine_type_with_control(oid, control);
    }
    if let Some((_, entry)) = crate::catalog::builtin_routines::SessionFunction::signature(
        original_name,
        binding,
        args.len(),
    ) {
        let oid = u32::try_from(entry.return_type).expect("procedure result OID");
        return crate::catalog::type_metadata::builtin_routine_type_with_control(oid, control);
    }
    if args.is_empty() {
        if let Some((_, entry)) =
            crate::catalog::builtin_routines::SessionValue::signature(original_name, binding)
        {
            let oid = u32::try_from(entry.return_type).expect("procedure result OID");
            return crate::catalog::type_metadata::builtin_routine_type_with_control(oid, control);
        }
    }
    if crate::catalog::builtin_routines::ArrayTransform::for_call(original_name, binding).is_some()
    {
        return array_type(
            FunctionTypeCall {
                name: original_name,
                binding,
                args,
            },
            &argument_types,
            explicit_variadic,
            params,
            resolver,
            control,
        );
    }
    if let Some(result) =
        crate::catalog::builtin_routines::ArrayResult::for_call(original_name, binding)
    {
        return result.resolve(first(), control);
    }
    if let Some(family) = crate::catalog::builtin_routines::CompatibleArrayCall::for_call(
        original_name,
        binding,
        args.len(),
    ) {
        super::signatures::validate_array_call(family, name, args, &effective_types)?;
        if !family.returns_array() {
            let oid = u32::try_from(family.result()).expect("procedure result OID");
            return crate::catalog::type_metadata::builtin_routine_type_with_control(oid, control);
        }
        let mut known = ProductionVec::new(*control);
        known.reserve(effective_types.len())?;
        for ty in effective_types.iter() {
            push_type(&mut known, copy(*ty, control)?, control)?;
        }
        return super::compatible_array_result_type(family, &known.finish()?, control);
    }
    match name {
        name if crate::semantics::is_age_lifecycle_function(name) => {
            inline(ColumnType::Void, control)
        }
        "pg_typeof" => inline(ColumnType::Regtype, control),
        "typeof"
        | "upper"
        | "lower"
        | "initcap"
        | "concat"
        | "concat_ws"
        | "replace"
        | "substr"
        | "left"
        | "right"
        | "chr"
        | "lpad"
        | "rpad"
        | "repeat"
        | "translate"
        | "format"
        | "encode"
        | "split_part"
        | "jsonb_pretty"
        | "to_char"
        | "merge_action"
        | "string_to_table"
        | "json_extract_path_text"
        | "jsonb_extract_path_text" => inline(ColumnType::Text, control),
        "json_extract_path" => inline(ColumnType::JSON, control),
        "jsonb_extract_path" | "json_delete_path" | "jsonb_set" | "jsonb_insert" => {
            inline(ColumnType::JSONB, control)
        }
        "aclexplode" => inline(ColumnType::Record, control),
        "starts_with" | "like" | "ilike" | "similar_to" | "regex_match_op" | "regex_imatch_op"
        | "isfinite" | "json_contains" | "json_contained_by" | "jsonpath_exists"
        | "jsonpath_match" | "st_within" | "st_dwithin" | "overlaps" => {
            inline(ColumnType::Boolean, control)
        }
        // An `unknown` operand selects the other operand's `||` as `oper_select_candidate` does, so it is typed by its parser identity rather than by its string value.
        "concat_op" => concat_type(effective(0), effective(1), control),
        "position" | "strpos" | "ascii" | "width_bucket" => inline(ColumnType::Integer, control),
        "abs" => copy(first().map(base_type), control),
        "round" | "trunc" | "ceil" | "ceiling" | "floor" | "sign" => {
            optional_inline(first().map(numeric_unary_result_type), control)
        }
        "factorial" | "extract" | "to_number" => inline(numeric_type(), control),
        "ln" | "log" | "log10" => {
            optional_inline(numeric_transcendental_type(args, &argument_types), control)
        }
        "sin" | "cos" | "tan" | "asin" | "acos" | "atan" | "atan2" | "sinh" | "cosh" | "tanh"
        | "exp" | "log2" | "degrees" | "radians" | "pi" | "st_distance" | "date_part" => {
            inline(ColumnType::DoublePrecision, control)
        }
        "string_to_array" => array(Some(&ColumnType::Text), control),
        "decode" => inline(ColumnType::Bytea, control),
        "current_timestamp" => inline(ColumnType::TimestampTz, control),
        "current_time" => inline(ColumnType::TimeTz, control),
        "localtime" => inline(ColumnType::Time, control),
        "localtimestamp" => inline(ColumnType::Timestamp, control),
        "current_date" | "make_date" => inline(ColumnType::Date, control),
        "make_interval" => inline(ColumnType::Interval, control),
        "date_trunc" => optional_inline(
            argument(1).map(|ty| match base_type(ty) {
                ColumnType::Interval => ColumnType::Interval,
                ColumnType::Timestamp => ColumnType::Timestamp,
                _ => ColumnType::TimestampTz,
            }),
            control,
        ),
        "current_catalog" => inline(ColumnType::Name, control),
        _ => extension_type(
            resolver,
            FunctionTypeCall {
                name: original_name,
                binding,
                args,
            },
            &argument_types,
            explicit_variadic,
            params,
            control,
        ),
    }
}

#[cfg(test)]
mod tests;
