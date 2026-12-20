//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Bind range-polymorphic functions while declared range identity is available.

mod declared;
pub(super) use declared::declared_result;
mod owned;
pub(super) use owned::bind_owned_call;

use super::call::{BindingCall, InferType};
use crate::ast::{
    ColumnType, FunctionBinding, FunctionDispatch, RangeFunctionOperation, RangeSubtype,
};
use crate::{SQLError, SQLParam};
use uqa_core::memory::{MemoryReservation, Produced, ProductionControl};

use crate::{schema::ScalarTypeSchema, ScalarExpr};

use super::{scalar_type_inner, FunctionTypeResolver};

pub(super) fn bind_call(
    name: String,
    binding: &mut Option<FunctionBinding>,
    args: &[ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: Option<&dyn FunctionTypeResolver>,
) -> String {
    let control = ProductionControl::uncontrolled();
    let mut infer = |expression: &ScalarExpr| {
        scalar_type_inner(expression, schema, params, resolver)?
            .map(|ty| {
                control
                    .finish(ty, control.empty_reservation())
                    .map_err(Into::into)
            })
            .transpose()
    };
    if let Ok(Some(selected)) = select_binding(
        &name,
        binding.as_ref(),
        args,
        &mut infer,
        resolver,
        &control,
    ) {
        crate::ast::FunctionBinding::rebind(
            binding,
            selected
                .into_uncontrolled()
                .expect("ordinary range binding"),
        );
    }
    name
}

#[cfg(test)]
pub(super) fn bind_call_with_control(
    call: Produced<BindingCall>,
    infer: &mut InferType<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<BindingCall>, SQLError> {
    let mut owner = super::call::CallOwner::new(call, control)?;
    bind_call_in_place_with_control(&mut owner.call, &mut owner.memory, infer, None, control)?;
    owner.finish(control)
}

/// The caller keeps the enclosing expression and its lease alive throughout mutation, including on errors and unwinding.
pub(super) fn bind_call_in_place_with_control(
    call: &mut BindingCall,
    memory: &mut Option<MemoryReservation>,
    infer: &mut InferType<'_>,
    resolver: Option<&dyn FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    super::call::check_memory(memory.as_ref(), control)?;
    let selected = select_binding(
        &call.name,
        call.binding.as_ref(),
        &call.arguments,
        infer,
        resolver,
        control,
    )?;
    let Some(selected) = selected else {
        return Ok(());
    };
    let (selected, extra) = selected.into_parts();
    *memory = control.combine(memory.take(), extra);
    crate::ast::FunctionBinding::rebind(&mut call.binding, selected);
    control.check()?;
    Ok(())
}

fn select_binding(
    name: &str,
    binding: Option<&FunctionBinding>,
    args: &[ScalarExpr],
    infer: &mut InferType<'_>,
    resolver: Option<&dyn FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<FunctionBinding>>, SQLError> {
    control.check()?;
    let previous = binding
        .filter(|binding| binding.builtin)
        .and_then(|binding| match binding.dispatch {
            Some(FunctionDispatch::Range {
                operation: RangeFunctionOperation::Contains | RangeFunctionOperation::ContainedBy,
                subtype,
                ..
            }) => Some(subtype),
            _ => None,
        });
    let syntax = binding.and_then(FunctionBinding::scalar_operator);
    if binding.is_some() && previous.is_none() && syntax.is_none() {
        return Ok(None);
    }
    let containment = crate::catalog::operators::CollectionOperator::from_call(name, binding);
    let operation = if let Some(collection) = containment {
        collection.range()
    } else if let Some(syntax) = syntax {
        if syntax != crate::catalog::operators::ScalarOperator::Adjacent {
            return Ok(None);
        }
        RangeFunctionOperation::Adjacent
    } else if let Some(operation) = function_operation(name) {
        operation
    } else {
        return Ok(None);
    };
    let Some(first) = args.first() else {
        return Ok(None);
    };
    let first_type = match super::call::infer_with_control(first, infer, control) {
        Ok(Some(ty)) => ty,
        Err(error) if matches!(error.sqlstate(), Some("53200" | "57014")) => return Err(error),
        Ok(None) | Err(_) => return Ok(None),
    };
    if !operation.accepts_input(&first_type, args.len()) {
        return Ok(None);
    }
    let second = if (containment.is_some() || operation == RangeFunctionOperation::Adjacent)
        && args.len() == 2
    {
        match super::call::infer_with_control(&args[1], infer, control) {
            Ok(Some(ty)) => Some(ty),
            Err(error) if matches!(error.sqlstate(), Some("53200" | "57014")) => return Err(error),
            Ok(None) | Err(_) => return Ok(None),
        }
    } else {
        None
    };
    let Some(dispatch) =
        typed_dispatch(operation, &first_type, second.as_deref(), resolver, control)?
    else {
        return Ok(None);
    };
    if let FunctionDispatch::Range { subtype, .. } = dispatch {
        if previous.is_some_and(|previous| previous != subtype) {
            return Ok(None);
        }
    }
    if binding.is_some_and(|binding| binding.dispatch == Some(dispatch)) {
        return Ok(None);
    }
    Ok(Some(FunctionBinding::dispatched_with_control(
        dispatch, control,
    )?))
}

pub(crate) fn typed_dispatch(
    operation: RangeFunctionOperation,
    left: &ColumnType,
    right: Option<&ColumnType>,
    resolver: Option<&dyn FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<Option<FunctionDispatch>, SQLError> {
    control.check()?;
    if let Some(dispatch) = declared::selection(operation, left, right, resolver, control)? {
        return Ok(Some(dispatch));
    }
    let Some(right) = right.filter(|_| {
        matches!(
            operation,
            RangeFunctionOperation::Contains | RangeFunctionOperation::ContainedBy
        )
    }) else {
        return Ok(
            range_identity(left).map(|(subtype, _, multirange)| FunctionDispatch::Range {
                operation,
                subtype,
                multirange,
            }),
        );
    };
    let contains = operation == RangeFunctionOperation::Contains;
    let (container, element) = if contains {
        (left, right)
    } else {
        (right, left)
    };
    let Some((subtype, _, multirange)) = range_identity(container) else {
        return Ok(None);
    };
    let (operation, multirange) = if let Some((other, _, _)) = range_identity(element) {
        if subtype != other {
            return Ok(None);
        }
        let (_, _, left_multirange) = range_identity(left).expect("both operands are ranges");
        (
            if contains {
                RangeFunctionOperation::Contains
            } else {
                RangeFunctionOperation::ContainedBy
            },
            left_multirange,
        )
    } else {
        // `anyelement` retains domain identity, unlike the range operand's domain-to-base lookup. Numeric and temporal modifiers do not change its type OID.
        if *element.without_type_modifiers_with_control(control)? != subtype.scalar_type() {
            return Ok(None);
        }
        (
            if contains {
                RangeFunctionOperation::ContainsElement
            } else {
                RangeFunctionOperation::ElementContainedBy
            },
            multirange,
        )
    };
    Ok(Some(FunctionDispatch::Range {
        operation,
        subtype,
        multirange,
    }))
}

pub(super) fn function_operation(name: &str) -> Option<RangeFunctionOperation> {
    let local = crate::semantics::native_routine_candidate(name);
    if let Some(op) = crate::catalog::operators::CollectionOperator::from_label(local) {
        return Some(op.range());
    }
    if crate::catalog::operators::ScalarOperator::Adjacent
        .label()
        .eq_ignore_ascii_case(local)
    {
        return Some(RangeFunctionOperation::Adjacent);
    }
    crate::catalog::builtin_routines::range_operation(name)
}

pub(super) fn function_type(
    name: &str,
    binding: Option<&FunctionBinding>,
    argument_types: &[Option<ColumnType>],
) -> Option<ColumnType> {
    if let Some(FunctionDispatch::Range {
        operation, subtype, ..
    }) = binding.and_then(|binding| binding.dispatch)
    {
        return Some(result_type(operation, subtype));
    }
    let local = crate::semantics::native_routine_candidate(name);
    if let Some(subtype) = subtype_for_constructor(local) {
        return Some(if local.eq_ignore_ascii_case(subtype.range_name()) {
            ColumnType::Range(subtype)
        } else {
            ColumnType::Multirange(subtype)
        });
    }
    let first = argument_types.first()?.as_ref()?;
    let (subtype, _, _) = range_identity(first)?;
    let operation = function_operation(name)?;
    if !operation.accepts_input(first, argument_types.len()) {
        return None;
    }
    Some(result_type(operation, subtype))
}

fn result_type(operation: RangeFunctionOperation, subtype: RangeSubtype) -> ColumnType {
    match operation {
        RangeFunctionOperation::Lower | RangeFunctionOperation::Upper => subtype.scalar_type(),
        RangeFunctionOperation::Merge => ColumnType::Range(subtype),
        RangeFunctionOperation::Multirange => ColumnType::Multirange(subtype),
        _ => ColumnType::Boolean,
    }
}

fn range_identity(ty: &ColumnType) -> Option<(RangeSubtype, &'static str, bool)> {
    match super::base_type(ty) {
        ColumnType::Range(subtype) => Some((*subtype, subtype.range_name(), false)),
        ColumnType::Multirange(subtype) => Some((*subtype, subtype.multirange_name(), true)),
        ColumnType::Domain { base, .. } => range_identity(base),
        _ => None,
    }
}

fn subtype_for_constructor(name: &str) -> Option<RangeSubtype> {
    [
        RangeSubtype::Integer,
        RangeSubtype::BigInteger,
        RangeSubtype::Numeric,
        RangeSubtype::Date,
        RangeSubtype::Timestamp,
        RangeSubtype::TimestampTz,
    ]
    .into_iter()
    .find(|subtype| {
        name.eq_ignore_ascii_case(subtype.range_name())
            || name.eq_ignore_ascii_case(subtype.multirange_name())
    })
}

/// Resolve a bound range call without reconstructing the operation from the source spelling.
pub(crate) fn range_source_result(
    binding: &FunctionBinding,
    inputs: &[Option<ColumnType>],
    resolver: &dyn FunctionTypeResolver,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    match binding.dispatch {
        Some(FunctionDispatch::Range {
            operation, subtype, ..
        }) => Ok(Some(control.finish(
            result_type(operation, subtype),
            control.empty_reservation(),
        )?)),
        Some(FunctionDispatch::DeclaredRange { .. }) => declared_result(
            &binding.name,
            Some(binding),
            inputs,
            Some(resolver),
            control,
        ),
        _ => Err(SQLError::Internal("range call lost its input type".into())),
    }
}

/// Resolve procedure arguments from the selected signature. A known range
/// determines its sibling type and endpoint, but an endpoint alone cannot
/// identify a range declaration.
pub(super) fn bind_predicate(
    name: &str,
    binding: &mut FunctionBinding,
    entry: &crate::catalog::builtin_routines::BuiltinRoutineCatalogEntry,
    operation: RangeFunctionOperation,
    call: super::RoutineCallDescriptor<'_>,
    resolver: Option<&dyn FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<Option<MemoryReservation>, SQLError> {
    use crate::catalog::operators::OperandType as T;
    use crate::catalog::type_metadata::pg_type_oid;
    let mismatch = || {
        super::function_resolution_error(
            "42883",
            name,
            call.argument_names,
            call.argument_types,
            "does not exist",
        )
    };
    let [left, right] = entry.argument_types else {
        return Err(mismatch());
    };
    let parameters = [*left, *right].map(|oid| u32::try_from(oid).ok().and_then(T::from_oid));
    let (input, multirange) = parameters
        .iter()
        .zip(call.argument_types)
        .find_map(|(parameter, ty)| match parameter {
            Some(T::AnyRange) => Some((ty.as_ref()?, false)),
            Some(T::AnyMultirange) => Some((ty.as_ref()?, true)),
            _ => None,
        })
        .ok_or_else(|| {
            let unknown = parameters
                .into_iter()
                .flatten()
                .find(|p| matches!(p, T::AnyRange | T::AnyMultirange))
                .filter(|_| call.argument_types.iter().any(Option::is_some));
            unknown.map_or_else(super::polymorphic_unknown, |p| {
                super::common::unknown_polymorphic_argument(p.catalog_name())
            })
        })?;
    let family = super::routine_signature::range_actual(
        Some(input),
        multirange,
        resolver.and_then(|r| r.enum_labels()),
        control,
    )?
    .ok_or_else(mismatch)?;
    let target = |parameter| match parameter {
        Some(T::AnyRange) => Ok(&*family.range),
        Some(T::AnyMultirange) => Ok(&*family.multi),
        Some(T::AnyElement) => Ok(&*family.endpoint),
        _ => Err(mismatch()),
    };
    let targets = [target(parameters[0])?, target(parameters[1])?];
    for ((parameter, actual), expected) in parameters.iter().zip(call.argument_types).zip(targets) {
        if let Some(actual) = actual {
            let actual = if *parameter == Some(T::AnyElement) {
                actual
            } else {
                super::base_type(actual)
            };
            if pg_type_oid(actual) != pg_type_oid(expected) {
                return Err(mismatch());
            }
        }
    }
    let primary = usize::from(operation == RangeFunctionOperation::ElementContainedBy);
    binding.dispatch = Some(
        typed_dispatch(operation, targets[primary], None, resolver, control)?
            .ok_or_else(mismatch)?,
    );
    if call.argument_types.iter().all(Option::is_some) {
        return Ok(control.empty_reservation());
    }
    let types = super::text_output::input_types(targets.into_iter().map(Some), control)?;
    let (types, memory) = types.into_parts();
    binding.value_binding = types;
    Ok(memory)
}
