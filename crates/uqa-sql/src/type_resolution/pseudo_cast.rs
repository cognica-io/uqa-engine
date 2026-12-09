//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` accepts polymorphic cast targets before it tries ordinary binary or I/O coercion.

use crate::{ast::ExpressionPseudoType as P, ColumnType, SQLError};
use uqa_core::{
    memory::{Produced, ProductionControl},
    Value,
};

#[derive(Clone, Copy, PartialEq, Eq)]
pub(crate) enum Input {
    Expression,
    Null,
    String,
}

impl Input {
    pub(crate) fn expression(expr: &crate::ScalarExpr) -> Self {
        match expr {
            crate::ScalarExpr::Literal(value) => Self::value(value),
            _ => Self::Expression,
        }
    }

    fn value(value: &Value) -> Self {
        match value {
            Value::Null => Self::Null,
            Value::Str(_) => Self::String,
            _ => Self::Expression,
        }
    }
}

#[derive(Debug, PartialEq, Eq)]
pub(crate) enum Coercion<'a> {
    Preserve,
    Unknown,
    Relabel(&'a ColumnType),
    InputFunction(&'a ColumnType),
}

/// Unknown constants go through the target's input function during analysis. An explicit I/O cast of a typed expression invokes it when the operand is evaluated.
pub(crate) fn select<'a>(
    target: &'a ColumnType,
    source: Option<&'a ColumnType>,
    input: Input,
    control: &ProductionControl<'_>,
) -> Result<Option<Coercion<'a>>, SQLError> {
    if !matches!(target, ColumnType::Pseudo(_) | ColumnType::AnyArray) {
        return Ok(None);
    }
    control.check()?;
    let source = source.filter(|ty| !matches!(ty, ColumnType::Pseudo(P::Unknown)));
    if matches!(
        target,
        ColumnType::Pseudo(P::Any | P::AnyElement | P::AnyCompatible)
    ) {
        return Ok(Some(Coercion::Preserve));
    }
    let base = source
        .map(|ty| {
            crate::catalog::work::inline(super::common::base_type_with_work(ty, control, &mut ()))
        })
        .transpose()?;
    let array = matches!(
        base,
        Some(ColumnType::Array(_) | ColumnType::Int2Vector | ColumnType::OidVector)
    );
    let coercion = match target {
        ColumnType::Pseudo(P::Trigger | P::EventTrigger) => match base {
            Some(ty) if ty == target => Some(Coercion::Preserve),
            Some(ty) if super::cast_compatibility::is_string_io_type(ty) => {
                Some(Coercion::InputFunction(target))
            }
            None if input == Input::Expression => Some(Coercion::Relabel(target)),
            None => return Err(rejected_input(target, control)?),
            Some(_) => None,
        },
        ColumnType::Pseudo(P::AnyNonArray | P::AnyCompatibleNonArray) => {
            (!array).then_some(Coercion::Preserve)
        }
        ColumnType::Pseudo(P::CString) => base
            .is_none_or(|ty| ty == target || super::cast_compatibility::is_string_io_type(ty))
            .then_some(Coercion::Relabel(target)),
        ColumnType::Pseudo(P::Unknown) => {
            if source.is_none() {
                Some(Coercion::Preserve)
            } else {
                base.filter(|ty| super::cast_compatibility::is_string_io_type(ty))
                    .map(|_| Coercion::Unknown)
            }
        }
        ColumnType::Pseudo(P::AnyEnum) => source
            .filter(|ty| matches!(ty, ColumnType::Enum(_)))
            .map(|_| Coercion::Preserve),
        ColumnType::AnyArray
        | ColumnType::Pseudo(
            P::AnyCompatibleArray
            | P::AnyRange
            | P::AnyCompatibleRange
            | P::AnyMultiRange
            | P::AnyCompatibleMultiRange,
        ) => {
            if let Some(base) = base {
                let matches = source == Some(target)
                    || match target {
                        ColumnType::AnyArray | ColumnType::Pseudo(P::AnyCompatibleArray) => array,
                        ColumnType::Pseudo(P::AnyRange | P::AnyCompatibleRange) => {
                            matches!(base, ColumnType::Range(_) | ColumnType::DeclaredRange(_))
                        }
                        _ => matches!(
                            base,
                            ColumnType::Multirange(_) | ColumnType::DeclaredMultirange(_)
                        ),
                    };
                matches.then_some(if matches!(source, Some(ColumnType::Domain { .. })) {
                    Coercion::Relabel(base)
                } else {
                    Coercion::Preserve
                })
            } else if input == Input::String {
                return Err(rejected_input(target, control)?);
            } else {
                Some(Coercion::Relabel(target))
            }
        }
        _ => return Ok(None),
    };
    if coercion.is_some() {
        return Ok(coercion);
    }
    let name = source
        .map(|ty| ty.regtype_name_with_control(control))
        .transpose()?;
    let target = target.regtype_name_with_control(control)?;
    Err(SQLError::Routine {
        sqlstate: "42846".into(),
        message: control
            .format(format_args!(
                "cannot cast type {} to {}",
                name.as_deref().map_or("unknown", String::as_str),
                &**target
            ))?
            .into_parts()
            .0,
    })
}

fn rejected_input(
    target: &ColumnType,
    control: &ProductionControl<'_>,
) -> Result<SQLError, SQLError> {
    let name = target.regtype_name_with_control(control)?;
    Ok(SQLError::Routine {
        sqlstate: "0A000".into(),
        message: control
            .format(format_args!("cannot accept a value of type {}", &**name))?
            .into_parts()
            .0,
    })
}

pub(crate) fn cast_value(
    target: &ColumnType,
    source: Option<&ColumnType>,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>, SQLError> {
    if let Some(Coercion::InputFunction(ty)) = select(target, source, Input::value(value), control)?
    {
        return Err(rejected_input(ty, control)?);
    }
    Ok(control.copy_value(value)?)
}

#[cfg(test)]
mod tests;
