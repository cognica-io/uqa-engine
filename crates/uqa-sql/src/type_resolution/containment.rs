//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` containment-operator type resolution and unknown-literal coercion.

mod owned;
pub(super) use owned::bind_owned_call;

use super::call::{BindingCall, InferType};
use crate::ast::ColumnType;
use crate::catalog::operators::CollectionOperator;
use crate::{SQLError, SQLParam};
use uqa_core::{
    memory::{MemoryReservation, Produced, ProductionControl},
    Value,
};

use crate::{schema::ScalarTypeSchema, ScalarExpr};

use super::common::base_type;
use super::functions::named_argument_value;
use super::{scalar_type_inner, FunctionTypeResolver};

pub(super) fn resolve_operator_type_with_control(
    operation: CollectionOperator,
    args: &[ScalarExpr],
    argument_types: &[Option<ColumnType>],
    resolver: Option<&dyn super::FunctionTypeResolver>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<ColumnType>>, SQLError> {
    control.check()?;
    if args.len() != 2 {
        return Err(SQLError::BadArity {
            name: operation.label().into(),
            expected: "2".into(),
            actual: args.len(),
        });
    }
    let left = argument_type(&args[0], argument_types[0].as_ref());
    let right = argument_type(&args[1], argument_types[1].as_ref());
    let symbol = operation.symbol();
    let compatible = match (&left, &right) {
        (Some(left), Some(right)) => match (base_type(left), base_type(right)) {
            (ColumnType::Inet, ColumnType::Inet) => operation == CollectionOperator::Overlap,
            (ColumnType::JSONB, ColumnType::JSONB) => operation != CollectionOperator::Overlap,
            (left, right)
                if super::array_element_type(left).is_some()
                    && super::array_element_type(right).is_some() =>
            {
                super::common::same_operator_type_with_control(left, right, control)?
            }
            _ => super::range::typed_dispatch(
                operation.range(),
                left,
                Some(right),
                resolver,
                control,
            )?
            .is_some(),
        },
        (Some(known), None) | (None, Some(known)) if supported_type(known) => {
            match base_type(known) {
                ColumnType::Inet => operation == CollectionOperator::Overlap,
                ColumnType::JSONB => operation != CollectionOperator::Overlap,
                _ => true,
            }
        }
        (Some(_), None) if operation == CollectionOperator::ContainedBy => {
            return Err(super::ambiguous_binary_operator(left, symbol, right));
        }
        (None, Some(_)) if operation == CollectionOperator::Contains => {
            return Err(super::ambiguous_binary_operator(left, symbol, right));
        }
        (Some(_), None) | (None, Some(_)) => false,
        (None, None) => {
            return Err(super::ambiguous_binary_operator(None, symbol, None));
        }
    };
    if compatible {
        return Ok(Some(
            control.finish(ColumnType::Boolean, control.empty_reservation())?,
        ));
    }
    Err(super::undefined_binary_operator(left, symbol, right))
}

pub(super) fn bind_unknown_arguments(
    args: &mut [ScalarExpr],
    schema: &dyn ScalarTypeSchema,
    params: &[SQLParam],
    resolver: Option<&dyn FunctionTypeResolver>,
) {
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
    if let Ok(Some(prepared)) = prepare_cast(args, &mut infer, &control) {
        let (index, ty) = prepared
            .into_uncontrolled()
            .expect("ordinary containment cast");
        install_cast(args, index, ty);
    }
}

#[cfg(test)]
pub(super) fn bind_unknown_arguments_with_control(
    call: Produced<BindingCall>,
    infer: &mut InferType<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<BindingCall>, SQLError> {
    let mut owner = super::call::CallOwner::new(call, control)?;
    bind_unknown_arguments_in_place_with_control(
        &mut owner.call,
        &mut owner.memory,
        infer,
        control,
    )?;
    owner.finish(control)
}

/// The caller keeps the enclosing expression and its lease alive throughout mutation, including on errors and unwinding.
pub(super) fn bind_unknown_arguments_in_place_with_control(
    call: &mut BindingCall,
    memory: &mut Option<MemoryReservation>,
    infer: &mut InferType<'_>,
    control: &ProductionControl<'_>,
) -> Result<(), SQLError> {
    super::call::check_memory(memory.as_ref(), control)?;
    let Some(prepared) = prepare_cast(&call.arguments, infer, control)? else {
        return Ok(());
    };
    let ((index, ty), extra) = prepared.into_parts();
    *memory = control.combine(memory.take(), extra);
    install_cast(&mut call.arguments, index, ty);
    control.check()?;
    Ok(())
}

fn install_cast(args: &mut [ScalarExpr], index: usize, ty: String) {
    let inner = std::mem::replace(&mut args[index], ScalarExpr::Literal(Value::Null));
    args[index] = ScalarExpr::Cast {
        implicit: true,
        expr: Box::new(inner),
        ty,
    };
}

fn prepare_cast(
    args: &[ScalarExpr],
    infer: &mut InferType<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<(usize, String)>>, SQLError> {
    let Some(prepared) = select_cast(args, infer, control)? else {
        return Ok(None);
    };
    let extra = control.reserve(size_of::<ScalarExpr>())?;
    let (prepared, memory) = prepared.into_parts();
    Ok(Some(
        control.finish(prepared, control.combine(memory, extra))?,
    ))
}

fn select_cast(
    args: &[ScalarExpr],
    infer: &mut InferType<'_>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<(usize, String)>>, SQLError> {
    control.check()?;
    if args.len() != 2 {
        return Ok(None);
    }
    let unknown = [is_unknown_literal(&args[0]), is_unknown_literal(&args[1])];
    let index = match unknown {
        [true, false] => 0,
        [false, true] => 1,
        _ => return Ok(None),
    };
    let known_type = match super::call::infer_with_control(
        named_argument_value(&args[1 - index]),
        infer,
        control,
    ) {
        Ok(Some(ty)) => ty,
        Err(error) if matches!(error.sqlstate(), Some("53200" | "57014")) => return Err(error),
        Ok(None) | Err(_) => return Ok(None),
    };
    let target = base_type(&known_type);
    if !supported_type(target) {
        return Ok(None);
    }
    let ty = target.catalog_name_with_control(control)?;
    let (ty, memory) = ty.into_parts();
    Ok(Some(control.finish((index, ty), memory)?))
}

fn argument_type<'a>(
    expression: &ScalarExpr,
    resolved_type: Option<&'a ColumnType>,
) -> Option<&'a ColumnType> {
    if is_unknown_literal(expression) {
        None
    } else {
        resolved_type
    }
}

fn is_unknown_literal(expression: &ScalarExpr) -> bool {
    matches!(
        named_argument_value(expression),
        ScalarExpr::Literal(Value::Str(_) | Value::Null)
    )
}

fn supported_type(ty: &ColumnType) -> bool {
    matches!(
        base_type(ty),
        ColumnType::Array(_)
            | ColumnType::Int2Vector
            | ColumnType::OidVector
            | ColumnType::JSONB
            | ColumnType::Inet
            | ColumnType::Range(_)
            | ColumnType::Multirange(_)
            | ColumnType::DeclaredRange(_)
            | ColumnType::DeclaredMultirange(_)
    )
}
