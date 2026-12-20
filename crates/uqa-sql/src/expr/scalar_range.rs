//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` range and multirange scalar functions and lowered operators.

use super::{
    range::{
        multirange_from_produced_ranges, native_comparison, parse_range_with_control,
        range_bound_flags, range_from_values_with_control, CompareBound, RangeComparisonValue,
    },
    CanonicalMultirange, CanonicalRange, Result, SQLError, Value,
};
use crate::ast::{FunctionBinding, FunctionDispatch, RangeFunctionOperation, RangeSubtype};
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

pub(super) fn selected(
    binding: &FunctionBinding,
    dispatch: FunctionDispatch,
    args: &[Value],
    engine: Option<&dyn super::EngineHook>,
    catalog: Option<&dyn super::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let inputs = predicate_inputs(binding, args, engine, catalog, control)?;
    let args = inputs.as_ref().map_or(args, |values| values.as_slice());
    match dispatch {
        FunctionDispatch::Range {
            operation,
            subtype,
            multirange,
        } => eval_dispatched_range_function_with_control(
            operation, subtype, multirange, args, control,
        ),
        FunctionDispatch::DeclaredRange {
            operation,
            type_oid,
        } => eval_declared_range_operation(operation, type_oid, args, catalog, engine, control),
        _ => unreachable!("selected range operation"),
    }
}

/// A selected procedure determines the target of every unknown literal.
/// Use its type input function before comparing bounds or checking elements.
fn predicate_inputs(
    binding: &FunctionBinding,
    args: &[Value],
    engine: Option<&dyn super::EngineHook>,
    catalog: Option<&dyn super::SQLValueCatalog>,
    control: &ProductionControl<'_>,
) -> Result<Option<Produced<Vec<Value>>>> {
    let Some(types) = binding.output_types() else {
        return Ok(None);
    };
    if !args.iter().any(|v| matches!(v, Value::Str(_))) {
        return Ok(None);
    }
    let mut values = ProductionVec::new(*control);
    values.reserve(args.len())?;
    for (index, value) in args.iter().enumerate() {
        let value = if let Value::Str(text) = value {
            let oid = types.get(index).ok_or_else(super::missing_type_output)?;
            let ty = super::type_by_oid_with_control(*oid, catalog, control)?;
            if let Some(engine) = engine {
                super::read_postgres_text_with_control(Some(text), &ty, engine, control)?
            } else {
                crate::assignment::conversion::convert_value_to_column_type_with_control(
                    control.copy_value(value)?,
                    &ty,
                    control,
                )?
            }
        } else {
            control.copy_value(value)?
        };
        values.push_produced(value)?;
    }
    Ok(Some(values.finish()?))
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
        Op::Merge => merge(subtype, multirange, args, control),
        Op::Multirange => multirange_constructor(subtype, args, control),
        _ => observe(
            operation,
            args,
            |value, primary| {
                if primary {
                    RangeSet::read(value, subtype, multirange, control)
                } else {
                    RangeSet::read_auto(value, subtype, control)
                }
            },
            &native_comparison(subtype),
            control,
        ),
    }
}

/// A stored predicate reads admitted endpoints using the class of the bound range.
/// Only an operator's second range can differ in cardinality from its first.
pub(super) fn eval_declared_range_operation(
    operation: Op,
    type_oid: u32,
    args: &[Value],
    catalog: Option<&dyn super::SQLValueCatalog>,
    engine: Option<&dyn super::EngineHook>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    if args.iter().any(|v| matches!(v, Value::Null)) {
        return inline_value(Value::Null, control);
    }
    let catalog = catalog.ok_or_else(super::missing_type_output)?;
    let descriptor = catalog.value_range_type(type_oid)?.ok_or_else(|| {
        SQLError::Internal(format!("cache lookup failed for range type {type_oid}"))
    })?;
    if operation == Op::Multirange {
        return engine
            .ok_or_else(super::missing_type_output)?
            .construct_multirange(descriptor.multirange_oid, args, control);
    }
    let read = |value: &Value, primary: bool| {
        let oid = if primary {
            type_oid
        } else {
            RangeComparisonValue::declared_physical_oid(value, Some(catalog))?
                .ok_or_else(|| SQLError::Internal("missing range operand".into()))?
        };
        // An untyped literal acquires the selected operand's input procedure,
        // including any canonical function on the declared range.
        let parsed;
        let value = if let Value::Str(text) = value {
            parsed = engine
                .ok_or_else(super::missing_type_output)?
                .read_range_input(oid, text, control)?;
            &*parsed
        } else {
            value
        };
        match RangeComparisonValue::from_declared_with_control(value, oid, Some(catalog), control)?
        {
            Some(RangeComparisonValue::DeclaredRange(range))
                if *range.identity() == descriptor.range_oid =>
            {
                Ok(RangeSet::Single(range))
            }
            Some(RangeComparisonValue::DeclaredMultirange(multi))
                if *multi.identity() == descriptor.range_oid =>
            {
                Ok(RangeSet::Multiple(multi))
            }
            _ => Err(SQLError::Internal("range types do not match".into())),
        }
    };
    let compare = |a: &Value, b: &Value, control: &ProductionControl<'_>| {
        catalog.compare_range_bounds(descriptor.range_oid, a, b, control)
    };
    if operation == Op::Merge {
        let bounds = match args {
            [value] if descriptor.multirange_oid == type_oid => {
                super::range::cover_bounds(read(value, true)?.ranges(), &compare, control)?
            }
            [first, last] if descriptor.range_oid == type_oid => {
                let first = read(first, true)?;
                // Both operands of the binary merge have the same declared range type.
                let last = read(last, true)?;
                super::range::cover_bounds(
                    first.ranges().iter().chain(last.ranges()),
                    &compare,
                    control,
                )?
            }
            _ => {
                return Err(SQLError::TypeMismatch(
                    "invalid range_merge arguments".into(),
                ))
            }
        };
        return engine
            .ok_or_else(super::missing_type_output)?
            .construct_range(descriptor.range_oid, bounds, control);
    }
    observe(operation, args, read, &compare, control)
}

fn observe<I: PartialEq>(
    operation: Op,
    args: &[Value],
    read: impl Fn(&Value, bool) -> Result<RangeSet<I>>,
    compare: &CompareBound<'_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if operation.is_accessor() {
        let [argument] = args else {
            return Err(SQLError::TypeMismatch(format!(
                "{} takes 1 argument",
                operation.label()
            )));
        };
        return accessor(operation, &read(argument, true)?, control);
    }
    let [left, right] = args else {
        return Err(SQLError::TypeMismatch(format!(
            "{} takes 2 arguments",
            operation.label()
        )));
    };
    if matches!(operation, Op::ContainsElement | Op::ElementContainedBy) {
        let (range, element) = if operation == Op::ContainsElement {
            (left, right)
        } else {
            (right, left)
        };
        for member in read(range, true)?.ranges() {
            if member.contains_value_with_control(element, compare, control)? {
                return inline_value(Value::Bool(true), control);
            }
        }
        return inline_value(Value::Bool(false), control);
    }
    let left = read(left, true)?;
    let right = read(right, false)?;
    let result = match operation {
        Op::Overlap => left.overlaps(&right, compare, control)?,
        Op::Contains => left.contains(&right, compare, control)?,
        Op::ContainedBy => right.contains(&left, compare, control)?,
        Op::Adjacent => left.adjacent(&right, compare, control)?,
        Op::StrictlyLeft | Op::StrictlyRight | Op::DoesNotExtendRight | Op::DoesNotExtendLeft => {
            CanonicalRange::relative_position(
                left.ranges(),
                right.ranges(),
                operation,
                compare,
                control,
            )?
        }
        _ => return Err(SQLError::Internal("expected a range predicate".into())),
    };
    inline_value(Value::Bool(result), control)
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

fn accessor<I: PartialEq>(
    operation: Op,
    ranges: &RangeSet<I>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if operation == Op::IsEmpty {
        return inline_value(
            Value::Bool(ranges.ranges().first().is_none_or(CanonicalRange::is_empty)),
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
    routine_oid: u32,
    arguments: &[Value],
    catalog: &dyn super::EngineHook,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    use super::SQLValueCatalog;
    use crate::ast::UserTypeKind;
    use crate::catalog::range_type::constructors::{
        ConstructorArgument::{Endpoint, Flags, Range, VariadicRanges},
        RANGE_CONSTRUCTORS,
    };
    control.check()?;
    let constructor = super::EngineValueCatalog(catalog)
        .value_range_type(result.oid)?
        .and_then(|description| description.constructor_oids)
        .and_then(|oids| {
            oids.into_iter()
                .zip(&RANGE_CONSTRUCTORS)
                .find_map(|(oid, constructor)| (oid == routine_oid).then_some(constructor))
        })
        .ok_or_else(|| SQLError::Internal(format!("missing range constructor {routine_oid}")))?;
    match (result.kind, constructor.arguments, arguments) {
        (UserTypeKind::Range, [Endpoint, Endpoint], [lower, upper])
        | (UserTypeKind::Range, [Endpoint, Endpoint, Flags], [lower, upper, _]) => {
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
        (UserTypeKind::Multirange, [], []) | (UserTypeKind::Multirange, [Range], [_]) => {
            catalog.construct_multirange(result.oid, arguments, control)
        }
        (UserTypeKind::Multirange, [VariadicRanges], [argument]) => {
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
            "invalid catalog range constructor {routine_oid}"
        ))),
    }
}

#[cfg(test)]
mod tests;
