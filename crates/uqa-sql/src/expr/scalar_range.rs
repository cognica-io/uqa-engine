//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` range and multirange scalar functions and lowered operators.

use super::{
    range::{
        multirange_from_produced_ranges, parse_range_with_control, range_bound_flags,
        range_from_values_with_control,
    },
    CanonicalMultirange, CanonicalRange, Result, SQLError, Value,
};
use crate::ast::{RangeFunctionOperation, RangeSubtype};
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};
use RangeFunctionOperation as Op;

mod sets;
use sets::RangeSet;

const SUBTYPES: &[RangeSubtype] = &[
    RangeSubtype::Integer,
    RangeSubtype::BigInteger,
    RangeSubtype::Numeric,
    RangeSubtype::Date,
    RangeSubtype::Timestamp,
    RangeSubtype::TimestampTz,
];

#[cfg(test)]
pub(super) fn eval_range_functions(name: &str, args: &[Value]) -> Option<Result<Value>> {
    eval_range_functions_with_control(name, args, &ProductionControl::uncontrolled())
        .map(|result| result.map(|value| value.into_uncontrolled().expect("ordinary range result")))
}

pub(super) fn eval_range_functions_with_control(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    if let Some(result) = super::range::subtype_distance::evaluate(name, args, control) {
        return Some(result);
    }
    if let Some(subtype) = SUBTYPES
        .iter()
        .copied()
        .find(|subtype| name == subtype.range_name())
    {
        return Some(range_constructor(subtype, args, control));
    }
    if let Some(subtype) = SUBTYPES
        .iter()
        .copied()
        .find(|subtype| name == subtype.multirange_name())
    {
        return Some(multirange_constructor(subtype, args, control));
    }
    None
}

#[cfg(test)]
pub(super) fn eval_dispatched_range_function(
    operation: RangeFunctionOperation,
    subtype: RangeSubtype,
    multirange: bool,
    args: &[Value],
) -> Result<Value> {
    Ok(eval_dispatched_range_function_with_control(
        operation,
        subtype,
        multirange,
        args,
        &ProductionControl::uncontrolled(),
    )?
    .into_uncontrolled()
    .expect("ordinary dispatched range result"))
}

pub(super) fn eval_dispatched_range_function_with_control(
    operation: RangeFunctionOperation,
    subtype: RangeSubtype,
    multirange: bool,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    for argument in args {
        control.check()?;
        if matches!(argument, Value::Null) {
            return inline_value(Value::Null, control);
        }
    }
    match operation {
        Op::Lower
        | Op::Upper
        | Op::IsEmpty
        | Op::LowerInclusive
        | Op::UpperInclusive
        | Op::LowerInfinite
        | Op::UpperInfinite => accessor(operation, subtype, multirange, args, control),
        Op::Merge => merge(subtype, multirange, args, control),
        Op::Multirange => multirange_constructor(subtype, args, control),
        Op::Overlap
        | Op::Contains
        | Op::ContainedBy
        | Op::Adjacent
        | Op::StrictlyLeft
        | Op::StrictlyRight
        | Op::DoesNotExtendRight
        | Op::DoesNotExtendLeft => operator(operation, subtype, multirange, args, control),
        Op::ContainsElement | Op::ElementContainedBy => {
            element_containment(operation, subtype, multirange, args, control)
        }
    }
}

fn range_constructor(
    subtype: RangeSubtype,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    if !matches!(args.len(), 2 | 3) {
        return Err(SQLError::TypeMismatch(format!(
            "{} takes 2 or 3 arguments",
            subtype.range_name()
        )));
    }
    let flags = constructor_flags(args, control)?;
    let range = range_from_values_with_control(&args[0], &args[1], flags, subtype, control)?;
    text_value(range.to_text_with_control(control)?, control)
}

fn constructor_flags(args: &[Value], control: &ProductionControl<'_>) -> Result<(bool, bool)> {
    let decoded = match args.get(2) {
        Some(Value::Datum(datum)) => Some(super::datums::read_with_control(datum, control)?),
        _ => None,
    };
    let bounds = match decoded.as_deref().or_else(|| args.get(2)) {
        None => Some("[)"),
        Some(Value::Null) => None,
        Some(Value::Str(bounds) | Value::FixedChar(bounds)) => Some(bounds.as_str()),
        Some(other) => {
            return Err(SQLError::TypeMismatch(format!(
                "range bounds must be text, got {other:?}"
            )))
        }
    };
    range_bound_flags(bounds)
}

fn multirange_array_members(array: &uqa_core::ArrayValue) -> Result<&[Value]> {
    if array.dimensions().len() > 1 {
        return Err(SQLError::Routine {
            sqlstate: "21000".into(),
            message: "multiranges cannot be constructed from multidimensional arrays".into(),
        });
    }
    Ok(array.elements())
}

fn multirange_constructor(
    subtype: RangeSubtype,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    let mut ranges = ProductionVec::new(*control);
    for argument in args {
        control.check()?;
        let decoded = match argument {
            Value::Datum(datum)
                if crate::catalog::type_metadata::builtin_array_element(datum.type_oid())
                    .is_some() =>
            {
                Some(super::datums::read_array_input_with_catalog_and_control(
                    datum, None, control,
                )?)
            }
            _ => None,
        };
        let argument = decoded.as_deref().unwrap_or(argument);
        match argument {
            Value::Str(text) | Value::FixedChar(text) => {
                ranges.push_produced(parse_range_with_control(text, subtype, control)?)?;
            }
            Value::Datum(datum)
                if matches!(
                    crate::catalog::type_metadata::builtin_scalar_type(datum.type_oid()),
                    Some(crate::ColumnType::Range(_))
                ) =>
            {
                ranges.push_produced(RangeSet::single(argument, subtype, control)?)?;
            }
            Value::Array(array) => {
                for value in multirange_array_members(array)? {
                    control.check()?;
                    if matches!(value, Value::Null) {
                        return Err(null_multirange_member());
                    }
                    ranges.push_produced(RangeSet::single(value, subtype, control)?)?;
                }
            }
            Value::Null if args.len() == 1 => return inline_value(Value::Null, control),
            Value::Null => return Err(null_multirange_member()),
            other => {
                return Err(SQLError::TypeMismatch(format!(
                    "{} requires range arguments, got {other:?}",
                    subtype.multirange_name()
                )))
            }
        }
    }
    let ranges = multirange_from_produced_ranges(subtype, ranges.finish()?, control)?;
    text_value(ranges.to_text_with_control(control)?, control)
}

fn null_multirange_member() -> SQLError {
    SQLError::Routine {
        sqlstate: "22004".into(),
        message: "multirange values cannot contain null members".into(),
    }
}

fn accessor(
    operation: RangeFunctionOperation,
    subtype: RangeSubtype,
    multirange: bool,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let [argument] = args else {
        return Err(SQLError::TypeMismatch(format!(
            "{} takes 1 argument",
            operation.label()
        )));
    };
    let ranges = RangeSet::read(argument, subtype, multirange, control)?;
    if operation == Op::IsEmpty {
        return inline_value(
            Value::Bool(if multirange {
                ranges.ranges().is_empty()
            } else {
                ranges
                    .ranges()
                    .first()
                    .is_some_and(CanonicalRange::is_empty)
            }),
            control,
        );
    }
    let range = match operation {
        Op::Lower | Op::LowerInclusive | Op::LowerInfinite => ranges.ranges().first(),
        Op::Upper | Op::UpperInclusive | Op::UpperInfinite => ranges.ranges().last(),
        _ => unreachable!("selected range accessor"),
    };
    let Some(range) = range.filter(|range| !range.is_empty()) else {
        return inline_value(
            match operation {
                Op::Lower | Op::Upper => Value::Null,
                _ => Value::Bool(false),
            },
            control,
        );
    };
    match operation {
        Op::Lower | Op::Upper => {
            let bound = if operation == Op::Lower {
                range.lower()
            } else {
                range.upper()
            };
            match bound {
                Some(value) => Ok(control.copy_value(value)?),
                None => inline_value(Value::Null, control),
            }
        }
        Op::LowerInclusive => inline_value(
            Value::Bool(range.lower().is_some() && range.lower_inclusive()),
            control,
        ),
        Op::UpperInclusive => inline_value(
            Value::Bool(range.upper().is_some() && range.upper_inclusive()),
            control,
        ),
        Op::LowerInfinite => inline_value(Value::Bool(range.lower().is_none()), control),
        Op::UpperInfinite => inline_value(Value::Bool(range.upper().is_none()), control),
        _ => unreachable!(),
    }
}

fn merge(
    subtype: RangeSubtype,
    multirange: bool,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let merged = if multirange {
        let [argument] = args else {
            return Err(SQLError::TypeMismatch(
                "range_merge(multirange) takes 1 argument".into(),
            ));
        };
        RangeSet::multiple(argument, subtype, control)?.merge_cover_with_control(control)?
    } else {
        let [left, right] = args else {
            return Err(SQLError::TypeMismatch(
                "range_merge(range, range) takes 2 arguments".into(),
            ));
        };
        let left = RangeSet::single(left, subtype, control)?;
        let right = RangeSet::single(right, subtype, control)?;
        left.merge_cover_with_control(&right, control)?
    };
    text_value(merged.to_text_with_control(control)?, control)
}

fn operator(
    operation: RangeFunctionOperation,
    subtype: RangeSubtype,
    left_multirange: bool,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let [left, right] = args else {
        return Err(SQLError::TypeMismatch(format!(
            "{} takes 2 arguments",
            operation.label()
        )));
    };
    let left = RangeSet::read(left, subtype, left_multirange, control)?;
    let right = RangeSet::read_auto(right, subtype, control)?;
    inline_value(
        Value::Bool(match operation {
            Op::Overlap => left.overlaps(&right, control)?,
            Op::Contains => left.contains(&right, control)?,
            Op::ContainedBy => right.contains(&left, control)?,
            Op::Adjacent => left.adjacent(&right, control)?,
            Op::StrictlyLeft
            | Op::StrictlyRight
            | Op::DoesNotExtendRight
            | Op::DoesNotExtendLeft => CanonicalRange::relative_position(
                left.ranges(),
                right.ranges(),
                operation,
                control,
            )?,
            _ => unreachable!(),
        }),
        control,
    )
}

fn element_containment(
    operation: RangeFunctionOperation,
    subtype: RangeSubtype,
    multirange: bool,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let [left, right] = args else {
        return Err(SQLError::TypeMismatch(format!(
            "{} takes 2 arguments",
            operation.label()
        )));
    };
    let (range, element) = if operation == Op::ContainsElement {
        (left, right)
    } else {
        (right, left)
    };
    let range = RangeSet::read(range, subtype, multirange, control)?;
    for member in range.ranges() {
        if member.contains_value_with_control(element, control)? {
            return inline_value(Value::Bool(true), control);
        }
    }
    inline_value(Value::Bool(false), control)
}

fn range_text(value: &Value) -> Result<&str> {
    match value {
        Value::Str(text) | Value::FixedChar(text) => Ok(text),
        other => Err(SQLError::TypeMismatch(format!(
            "range function requires a range value, got {other:?}"
        ))),
    }
}

fn text_value(text: Produced<String>, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    let (text, memory) = text.into_parts();
    Ok(control.finish(Value::Str(text), memory)?)
}

fn inline_value(value: Value, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    debug_assert!(matches!(value, Value::Null | Value::Bool(_)));
    Ok(control.finish(value, control.empty_reservation())?)
}

/// Dispatch a catalog-generated internal routine using its bound result type and already coerced arguments. Routine names and namespaces can change independently of the type.
pub fn evaluate_declared_range_constructor(
    result: crate::ast::UserTypeIdentity,
    source: &str,
    arguments: &[Value],
    catalog: &dyn super::EngineHook,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    use crate::ast::UserTypeKind;
    control.check()?;
    match (result.kind, source, arguments) {
        (UserTypeKind::Range, "range_constructor2", [lower, upper])
        | (UserTypeKind::Range, "range_constructor3", [lower, upper, _]) => {
            let (lower_inclusive, upper_inclusive) = constructor_flags(arguments, control)?;
            let endpoint = |value: &Value| {
                if matches!(value, Value::Null) {
                    return Ok(control.finish(None, control.empty_reservation())?);
                }
                let (value, memory) = control.copy_value(value)?.into_parts();
                Ok::<_, SQLError>(control.finish(Some(value), memory)?)
            };
            catalog.construct_range(
                result.oid,
                super::RangeBoundsInput::Bounds {
                    lower: endpoint(lower)?,
                    upper: endpoint(upper)?,
                    lower_inclusive,
                    upper_inclusive,
                },
                control,
            )
        }
        (UserTypeKind::Multirange, "multirange_constructor0", [])
        | (UserTypeKind::Multirange, "multirange_constructor1", [_]) => {
            catalog.construct_multirange(result.oid, arguments, control)
        }
        (UserTypeKind::Multirange, "multirange_constructor2", [argument]) => {
            let decoded = if let Value::Datum(datum) = argument {
                Some(super::datums::read_array_input_with_catalog_and_control(
                    datum,
                    Some(&super::EngineValueCatalog(catalog)),
                    control,
                )?)
            } else {
                None
            };
            let Some(Value::Array(array)) = decoded.as_deref().or(Some(argument)) else {
                return Err(SQLError::Internal(
                    "variadic range constructor requires an array".into(),
                ));
            };
            catalog.construct_multirange(result.oid, multirange_array_members(array)?, control)
        }
        _ => Err(SQLError::Internal(format!(
            "invalid catalog range constructor {source}"
        ))),
    }
}

#[cfg(test)]
mod tests;
