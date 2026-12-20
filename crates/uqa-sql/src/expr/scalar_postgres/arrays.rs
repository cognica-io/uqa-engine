//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Array transforms retain their output and traverse borrowed input under the invoking allowance.

use super::super::{
    binary::{
        array_declaration, equal_typed_values_with_enum_catalog, require_array_element_support,
        ComparisonSupport,
    },
    conversion::{nonnegative_usize, to_i64_with_control},
    out_of_range, ArrayValue, Result, SQLError, Value,
};
use crate::catalog::operators::CollectionOperator;
use uqa_core::memory::{Produced, ProductionControl, ProductionVec};

pub(in crate::expr) fn eval_postgres_arrays_with_control(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    eval_postgres_arrays_with_catalog(name, args, control, None)
}

pub(in crate::expr) fn eval_postgres_arrays_with_catalog(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
) -> Option<Result<Produced<Value>>> {
    use crate::catalog::builtin_routines::ValueOutput;
    if ValueOutput::native(name) == Some(ValueOutput::ArrayToString) {
        return Some(join(args, control));
    }
    if let Some(operation) = CollectionOperator::from_label(name) {
        return Some(collection_predicate(operation, args, control, catalog));
    }
    if !matches!(
        name,
        "array_positions" | "array_replace" | "array_fill" | "trim_array"
    ) {
        return None;
    }
    Some((|| {
        control.check()?;
        match name {
            "array_positions" => positions(args, control, catalog),
            "array_replace" => replace(args, control, catalog),
            "array_fill" => fill(args, control),
            "trim_array" => trim(args, control),
            _ => unreachable!("array family checked before dispatch"),
        }
    })())
}

fn inline(value: Value, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    Ok(control.finish(value, control.empty_reservation())?)
}

fn positions(
    args: &[Value],
    control: &ProductionControl<'_>,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
) -> Result<Produced<Value>> {
    if args.len() != 2 {
        return Err(SQLError::TypeMismatch(
            "array_positions takes 2 args".into(),
        ));
    }
    match args[0].array_view() {
        Some(array) if array.dimensions().len() <= 1 => {
            let lower = i64::from(array.lower_bound(0).unwrap_or(1));
            if array.elements().is_empty()
                || (matches!(args[1], Value::Null)
                    && !crate::expr::scalar_array::contains_null(array, control)?)
            {
                return build(
                    ProductionVec::new(*control).finish()?,
                    None,
                    control,
                    "invalid array result",
                );
            }
            crate::expr::binary::require_array_element_support(
                array,
                catalog,
                control,
                crate::expr::binary::ComparisonSupport::Equality,
                "42883",
            )?;
            let mut positions = ProductionVec::new(*control);
            for (index, value) in array.elements().iter().enumerate() {
                if crate::expr::binary::equal_typed_values_with_enum_catalog(
                    &args[1], value, control, catalog,
                )? {
                    let position = i64::try_from(index)
                        .ok()
                        .and_then(|index| lower.checked_add(index))
                        .ok_or_else(|| out_of_range("array position"))?;
                    positions.push_produced(inline(Value::Int(position), control)?)?;
                }
            }
            build(positions.finish()?, None, control, "invalid array result")
        }
        Some(_) => Err(SQLError::Routine {
            sqlstate: "0A000".into(),
            message: "searching for elements in multidimensional arrays is not supported".into(),
        }),
        None if matches!(args[0], Value::Null) => inline(Value::Null, control),
        None => Err(SQLError::TypeMismatch(format!(
            "array_positions: not an array {:?}",
            args[0]
        ))),
    }
}

fn replace(
    args: &[Value],
    control: &ProductionControl<'_>,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
) -> Result<Produced<Value>> {
    if args.len() != 3 {
        return Err(SQLError::TypeMismatch("array_replace takes 3 args".into()));
    }
    match args[0].array_view() {
        Some(array) => {
            if !array.elements().is_empty() {
                crate::expr::binary::require_array_element_support(
                    array,
                    catalog,
                    control,
                    crate::expr::binary::ComparisonSupport::Equality,
                    "42883",
                )?;
            }
            let elements =
                replace_elements(array.elements(), &args[1], &args[2], control, catalog)?;
            let output = build(
                elements,
                Some(bounds(array.lower_bounds(), control)?),
                control,
                "array dimensions do not match",
            )?;
            crate::expr::scalar_array::preserve_polymorphic_array_type(&args[0], output, control)
        }
        None if matches!(args[0], Value::Null) => inline(Value::Null, control),
        None => Err(SQLError::TypeMismatch(format!(
            "array_replace: not an array {:?}",
            args[0]
        ))),
    }
}

fn replace_elements(
    elements: &[Value],
    from: &Value,
    to: &Value,
    control: &ProductionControl<'_>,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
) -> Result<Produced<Vec<Value>>> {
    let mut output = ProductionVec::new(*control);
    output.reserve(elements.len())?;
    for value in elements {
        let value = match value {
            Value::List(nested) => list(
                replace_elements(nested, from, to, control, catalog)?,
                control,
            )?,
            value
                if crate::expr::binary::equal_typed_values_with_enum_catalog(
                    value, from, control, catalog,
                )? =>
            {
                control.copy_value(to)?
            }
            value => control.copy_value(value)?,
        };
        output.push_produced(value)?;
    }
    Ok(output.finish()?)
}

pub(super) fn join(args: &[Value], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    control.check()?;
    if !(2..=3).contains(&args.len()) {
        return Err(SQLError::TypeMismatch(
            "array_to_string takes 2-3 args".into(),
        ));
    }
    let Some(array) = args[0].array_view() else {
        if matches!(args[0], Value::Null) {
            return inline(Value::Null, control);
        }
        return Err(SQLError::TypeMismatch(format!(
            "array_to_string: not an array {:?}",
            args[0]
        )));
    };
    if matches!(args[1], Value::Null) {
        return inline(Value::Null, control);
    }
    let separator = crate::expr::conversion::argument_text(&args[1], control)?;
    let null_text = args.get(2).filter(|value| !matches!(value, Value::Null));
    let mut elements = array.elements_with_control(control)?;
    let mut output = crate::expr::text_size::TextBuffer::new(control);
    let mut first = true;
    while let Some(value) = elements.next_element()? {
        let value = if matches!(value, Value::Null) {
            let Some(value) = null_text else {
                continue;
            };
            value
        } else {
            value
        };
        if !first {
            output.push_str(&separator)?;
        }
        first = false;
        output.push_str(&crate::expr::conversion::argument_text(value, control)?)?;
    }
    let (value, memory) = output.finish()?.into_parts();
    Ok(control.finish(Value::Str(value), memory)?)
}

fn fill(args: &[Value], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    if !(2..=3).contains(&args.len()) {
        return Err(SQLError::TypeMismatch(
            "array_fill takes 2 or 3 args".into(),
        ));
    }
    if matches!(args[1], Value::Null)
        || args
            .get(2)
            .is_some_and(|value| matches!(value, Value::Null))
    {
        return inline(Value::Null, control);
    }
    let Value::Array(input) = &args[1] else {
        return Err(SQLError::TypeMismatch(
            "array_fill: dimensions must be an integer array".into(),
        ));
    };
    if input.dimensions().len() != 1 {
        return Err(SQLError::TypeMismatch(
            "array_fill: dimensions must be one-dimensional".into(),
        ));
    }
    let mut dimensions = ProductionVec::new(*control);
    for dimension in input.elements() {
        dimensions.push_copy(nonnegative_usize(
            to_i64_with_control(dimension, control)?,
            "array_fill dimension",
        )?)?;
    }
    let dimensions = dimensions.finish()?;
    if dimensions.is_empty() || dimensions.len() > 6 {
        return Err(SQLError::TypeMismatch(
            "array_fill requires between 1 and 6 dimensions".into(),
        ));
    }
    let mut lower_bounds = ProductionVec::new(*control);
    match args.get(2) {
        None => {
            for _ in &*dimensions {
                lower_bounds.push_copy(1)?;
            }
        }
        Some(Value::Array(bounds)) if bounds.dimensions().len() == 1 => {
            for bound in bounds.elements() {
                lower_bounds.push_copy(
                    i32::try_from(to_i64_with_control(bound, control)?)
                        .map_err(|_| out_of_range("array lower bound"))?,
                )?;
            }
        }
        Some(_) => {
            return Err(SQLError::TypeMismatch(
                "array_fill: lower bounds must be a one-dimensional integer array".into(),
            ));
        }
    }
    if lower_bounds.len() != dimensions.len() {
        return Err(SQLError::TypeMismatch(
            "wrong number of array subscripts".into(),
        ));
    }
    if dimensions.contains(&0) {
        return build(
            ProductionVec::new(*control).finish()?,
            None,
            control,
            "invalid empty array",
        );
    }
    let elements = filled_elements(&args[0], &dimensions, control)?;
    build(
        elements,
        Some(lower_bounds.finish()?),
        control,
        "invalid array dimensions",
    )
}

fn filled_elements(
    value: &Value,
    dimensions: &[usize],
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<Value>>> {
    let mut output = ProductionVec::new(*control);
    output.reserve(dimensions[0])?;
    if dimensions.len() == 1 {
        for _ in 0..dimensions[0] {
            output.push_produced(control.copy_value(value)?)?;
        }
    } else {
        let nested = list(filled_elements(value, &dimensions[1..], control)?, control)?;
        for _ in 1..dimensions[0] {
            output.push_produced(control.copy_value(&nested)?)?;
        }
        if dimensions[0] != 0 {
            output.push_produced(nested)?;
        }
    }
    Ok(output.finish()?)
}

/// Draw first-dimension slices without replacement. Only indices and selected
/// values are retained, even when array elements contain large payloads.
pub(in crate::expr) fn sample(
    input: &Value,
    count: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if matches!(input, Value::Null) || matches!(count, Value::Null) {
        return inline(Value::Null, control);
    }
    let array = input
        .array_view()
        .ok_or_else(|| SQLError::TypeMismatch("array_sample: not an array".into()))?;
    let length = array.elements().len();
    let count = usize::try_from(to_i64_with_control(count, control)?)
        .ok()
        .filter(|count| *count <= length)
        .ok_or_else(|| SQLError::Routine {
            sqlstate: "22023".into(),
            message: format!("sample size must be between 0 and {length}"),
        })?;
    let mut elements = ProductionVec::new(*control);
    if count != 0 {
        let mut indices = ProductionVec::new(*control);
        indices.reserve(length)?;
        for index in 0..length {
            indices.push_copy(index)?;
        }
        elements.reserve(count)?;
        for offset in 0..count {
            let chosen = offset + crate::expr::random::sample_index(length - offset)?;
            indices.as_mut_slice().swap(offset, chosen);
            elements.push_produced(control.copy_value(&array.elements()[indices[offset]])?)?;
        }
    }
    let mut lower_bounds = ProductionVec::new(*control);
    for (index, &bound) in array.lower_bounds().iter().enumerate() {
        lower_bounds.push_copy(if index == 0 { 1 } else { bound })?;
    }
    let result = build(
        elements.finish()?,
        Some(lower_bounds.finish()?),
        control,
        "array dimensions do not match",
    )?;
    crate::expr::scalar_array::preserve_polymorphic_array_type(input, result, control)
}

fn trim(args: &[Value], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    if args.len() != 2 {
        return Err(SQLError::TypeMismatch("trim_array takes 2 args".into()));
    }
    let Some(array) = args[0].array_view() else {
        if matches!(args[0], Value::Null) {
            return inline(Value::Null, control);
        }
        return Err(SQLError::TypeMismatch("trim_array: not an array".into()));
    };
    let count = usize::try_from(to_i64_with_control(&args[1], control)?).ok();
    if count.is_none_or(|count| count > array.elements().len()) {
        return Err(SQLError::Routine {
            sqlstate: "2202E".into(),
            message: format!(
                "number of elements to trim must be between 0 and {}",
                array.elements().len()
            ),
        });
    }
    let count = count.ok_or_else(|| out_of_range("array trim count"))?;
    let mut elements = ProductionVec::new(*control);
    for value in &array.elements()[..array.elements().len() - count] {
        elements.push_produced(control.copy_value(value)?)?;
    }
    let mut lower_bounds = ProductionVec::new(*control);
    for _ in array.lower_bounds() {
        lower_bounds.push_copy(1)?;
    }
    let output = build(
        elements.finish()?,
        Some(lower_bounds.finish()?),
        control,
        "array dimensions do not match",
    )?;
    crate::expr::scalar_array::preserve_polymorphic_array_type(&args[0], output, control)
}

fn collection_predicate(
    op: CollectionOperator,
    args: &[Value],
    control: &ProductionControl<'_>,
    catalog: Option<&dyn crate::expr::SQLValueCatalog>,
) -> Result<Produced<Value>> {
    control.check()?;
    let [left, right] = args else {
        return Err(SQLError::TypeMismatch(format!(
            "operator {} takes 2 args, got {}",
            op.symbol(),
            args.len()
        )));
    };
    if matches!(left, Value::Null) || matches!(right, Value::Null) {
        return inline(Value::Null, control);
    }
    let (Some(left), Some(right)) = (left.array_view(), right.array_view()) else {
        if op != CollectionOperator::Overlap
            && matches!(
                (left, right),
                (Value::JsonB(_), Value::JsonB(_) | Value::Str(_))
                    | (Value::Str(_), Value::JsonB(_))
            )
        {
            return super::super::json::contains(
                args,
                op == CollectionOperator::ContainedBy,
                control,
            );
        }
        return Err(SQLError::TypeMismatch(format!(
            "invalid operands for operator {}",
            op.symbol()
        )));
    };
    let declared = array_declaration(left, right)?;
    require_array_element_support(
        declared,
        catalog,
        control,
        ComparisonSupport::Equality,
        "42883",
    )?;
    let (needles, candidates) = if op == CollectionOperator::Contains {
        (right, left)
    } else {
        (left, right)
    };
    let all = op != CollectionOperator::Overlap;
    let mut needles = needles.elements_with_control(control)?;
    while let Some(needle) = needles.next_element()? {
        let mut found = false;
        if !matches!(needle, Value::Null) {
            let mut elements = candidates.elements_with_control(control)?;
            while let Some(element) = elements.next_element()? {
                if !matches!(element, Value::Null)
                    && equal_typed_values_with_enum_catalog(needle, element, control, catalog)?
                {
                    found = true;
                    break;
                }
            }
        }
        if found != all {
            return inline(Value::Bool(found), control);
        }
    }
    inline(Value::Bool(all), control)
}

pub(super) fn bounds(
    values: &[i32],
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<i32>>> {
    let mut output = ProductionVec::new(*control);
    for value in values {
        output.push_copy(*value)?;
    }
    Ok(output.finish()?)
}

pub(super) fn list(
    elements: Produced<Vec<Value>>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let (value, memory) = elements.into_parts();
    Ok(control.finish(Value::List(value), memory)?)
}

pub(super) fn build(
    elements: Produced<Vec<Value>>,
    bounds: Option<Produced<Vec<i32>>>,
    control: &ProductionControl<'_>,
    invalid: &str,
) -> Result<Produced<Value>> {
    let output = if elements.is_empty() {
        drop(bounds);
        ArrayValue::try_new_with_control(elements, control)?
    } else if let Some(bounds) = bounds {
        ArrayValue::with_lower_bounds_with_control(elements, bounds, control)?
    } else {
        ArrayValue::try_new_with_control(elements, control)?
    }
    .ok_or_else(|| SQLError::TypeMismatch(invalid.into()))?;
    let (value, memory) = output.into_parts();
    Ok(control.finish(Value::Array(value), memory)?)
}

#[cfg(test)]
mod tests;
