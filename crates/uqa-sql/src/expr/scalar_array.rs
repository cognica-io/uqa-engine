//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Core `PostgreSQL` array built-ins share admitted result constructors.

use super::conversion::to_i64_with_control;
use super::{out_of_range, ArrayValue, Result, SQLError, Value};
use uqa_core::memory::{Produced, ProductionControl, ProductionString, ProductionVec};

mod order;
mod properties;

#[cfg(test)]
pub(super) fn eval_array_functions(name: &str, args: &[Value]) -> Option<Result<Value>> {
    eval_array_functions_with_control(name, args, &ProductionControl::uncontrolled())
        .map(|result| result.map(ordinary))
}

pub(super) fn eval_array_functions_with_control(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    eval_array_functions_with_catalog(name, args, control, None)
}

pub(super) fn eval_array_functions_with_catalog(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Option<Result<Produced<Value>>> {
    const NAMES: &[&str] = &[
        "array_length",
        "array_upper",
        "array_lower",
        "array_dims",
        "array_ndims",
        "cardinality",
        "array_cat",
        "array_append",
        "array_prepend",
        "array_remove",
        "array_position",
        "array_reverse",
        "array_sort",
        "unnest",
    ];
    NAMES
        .contains(&name)
        .then(|| eval_array_function(name, args, control, catalog))
}

pub(super) fn eval_dispatched_json_array_sort_with_control(
    args: &[Value],
    control: &ProductionControl<'_>,
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Result<Produced<Value>> {
    control.check()?;
    reordered(
        ArrayOrder::Sort {
            declared_json: true,
        },
        args,
        control,
        catalog,
    )
}

#[cfg(test)]
fn ordinary(value: Produced<Value>) -> Value {
    value.into_uncontrolled().expect("ordinary array result")
}

fn inline(value: Value, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    Ok(control.finish(value, control.empty_reservation())?)
}

fn eval_array_function(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Result<Produced<Value>> {
    control.check()?;
    match name {
        "array_length" | "array_upper" | "array_lower" | "array_ndims" | "cardinality" => {
            inline(properties::evaluate(name, args, control)?, control)
        }
        "array_dims" => dimensions(args, control),
        "array_cat" => concatenate_values(args, control),
        "array_append" => extend_array(ArrayEnd::Back, args, control),
        "array_prepend" => extend_array(ArrayEnd::Front, args, control),
        "array_remove" => remove(args, control, catalog),
        "array_position" => position(args, control, catalog),
        "array_reverse" => reordered(ArrayOrder::Reverse, args, control, catalog),
        "array_sort" => reordered(
            ArrayOrder::Sort {
                declared_json: false,
            },
            args,
            control,
            catalog,
        ),
        "unnest" => {
            require_arity(name, args, 1)?;
            let mut values = ProductionVec::new(*control);
            match &args[0] {
                Value::Array(array) => flatten_elements(array.elements(), &mut values, control)?,
                Value::LegacyVector(vector) => copy_into(vector.elements(), &mut values, control)?,
                Value::Null => {}
                other => return Err(not_an_array(name, other)),
            }
            list(values.finish()?, control)
        }
        _ => unreachable!("function family membership was checked before dispatch"),
    }
}

fn require_arity(name: &str, args: &[Value], count: usize) -> Result<()> {
    if args.len() == count {
        Ok(())
    } else {
        Err(SQLError::TypeMismatch(format!(
            "{name} takes {count} {}",
            if count == 1 { "arg" } else { "args" }
        )))
    }
}

fn dimensions(args: &[Value], control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    require_arity("array_dims", args, 1)?;
    let physical;
    let (dimensions, bounds) = match &args[0] {
        Value::Null => return inline(Value::Null, control),
        Value::Datum(datum) => {
            physical = super::datums::array_shape(datum, control)?;
            (physical.dimensions(), physical.lower_bounds())
        }
        Value::Array(array) => (array.dimensions(), array.lower_bounds()),
        Value::LegacyVector(vector) => (
            vector.as_array().dimensions(),
            vector.as_array().lower_bounds(),
        ),
        other => return Err(not_an_array("array_dims", other)),
    };
    if dimensions.is_empty() {
        return inline(Value::Null, control);
    }
    let mut output = ProductionString::new(*control);
    for (lower, length) in bounds.iter().zip(dimensions) {
        let length = i64::try_from(*length).map_err(|_| out_of_range("array dimension"))?;
        output.push_str(
            &control.format(format_args!("[{lower}:{}]", i64::from(*lower) + length - 1))?,
        )?;
    }
    let (text, memory) = output.finish()?.into_parts();
    Ok(control.finish(Value::Str(text), memory)?)
}

pub(super) fn concatenate_values(
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    require_arity("array_cat", args, 2)?;
    match (args[0].array_view(), args[1].array_view()) {
        (None, None) if args.iter().all(|value| matches!(value, Value::Null)) => {
            inline(Value::Null, control)
        }
        (None, Some(array)) if matches!(args[0], Value::Null) => {
            rebuild_array(array, copy_elements(array.elements(), control)?, control)
        }
        (Some(array), None) if matches!(args[1], Value::Null) => {
            rebuild_array(array, copy_elements(array.elements(), control)?, control)
        }
        (Some(left), Some(right)) => concatenate(left, right, control),
        _ => Err(SQLError::TypeMismatch(
            "array_cat: both args must be arrays".into(),
        )),
    }
}

#[derive(Clone, Copy)]
pub(super) enum ArrayEnd {
    Front,
    Back,
}

pub(super) fn extend_array(
    end: ArrayEnd,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    control.check()?;
    let (name, prepend) = match end {
        ArrayEnd::Front => ("array_prepend", true),
        ArrayEnd::Back => ("array_append", false),
    };
    require_arity(name, args, 2)?;
    let (source, item) = if prepend {
        (&args[1], &args[0])
    } else {
        (&args[0], &args[1])
    };
    let array = match source {
        Value::Array(array) if array.dimensions().len() <= 1 => Some(array),
        Value::LegacyVector(vector) => Some(vector.as_array()),
        Value::Array(_) => {
            return Err(SQLError::Routine {
                sqlstate: "22000".into(),
                message: "argument must be empty or one-dimensional array".into(),
            })
        }
        Value::Null => None,
        other => return Err(not_an_array(name, other)),
    };
    let mut elements = ProductionVec::new(*control);
    if prepend {
        elements.push_produced(control.copy_value(item)?)?;
    }
    if let Some(array) = array {
        copy_into(array.elements().iter(), &mut elements, control)?;
    }
    if !prepend {
        elements.push_produced(control.copy_value(item)?)?;
    }
    let elements = elements.finish()?;
    match array {
        Some(array) => rebuild_array(array, elements, control),
        None => finish_array(
            ArrayValue::try_new_with_control(elements, control)?,
            control,
            || SQLError::TypeMismatch("invalid array element".into()),
        ),
    }
}

fn remove(
    args: &[Value],
    control: &ProductionControl<'_>,
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Result<Produced<Value>> {
    require_arity("array_remove", args, 2)?;
    let array = match &args[0] {
        Value::Null => return inline(Value::Null, control),
        Value::Array(array) if array.dimensions().len() <= 1 => array,
        Value::LegacyVector(vector) => vector.as_array(),
        Value::Array(_) => {
            return Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: "removing elements from multidimensional arrays is not supported".into(),
            })
        }
        other => return Err(not_an_array("array_remove", other)),
    };
    if !array.elements().is_empty() {
        super::binary::require_array_element_support(
            array,
            catalog,
            control,
            super::binary::ComparisonSupport::Equality,
            "42883",
        )?;
    }
    let mut elements = ProductionVec::new(*control);
    for value in array.elements() {
        if !super::binary::equal_typed_values_with_enum_catalog(value, &args[1], control, catalog)?
        {
            elements.push_produced(control.copy_value(value)?)?;
        }
    }
    rebuild_array(array, elements.finish()?, control)
}

fn position(
    args: &[Value],
    control: &ProductionControl<'_>,
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Result<Produced<Value>> {
    if !(2..=3).contains(&args.len()) {
        return Err(SQLError::TypeMismatch(
            "array_position takes 2 or 3 args".into(),
        ));
    }
    let array = match &args[0] {
        Value::Null => return inline(Value::Null, control),
        Value::Array(array) if array.dimensions().len() <= 1 => array,
        Value::LegacyVector(vector) => vector.as_array(),
        Value::Array(_) => {
            return Err(SQLError::Routine {
                sqlstate: "0A000".into(),
                message: "searching for elements in multidimensional arrays is not supported"
                    .into(),
            })
        }
        other => return Err(not_an_array("array_position", other)),
    };
    if array.elements().is_empty()
        || (matches!(args[1], Value::Null) && !contains_null(array, control)?)
    {
        return inline(Value::Null, control);
    }
    let lower = i64::from(array.lower_bound(0).unwrap_or(1));
    let start = match args.get(2) {
        Some(Value::Null) => {
            return Err(SQLError::Routine {
                sqlstate: "22004".into(),
                message: "initial position must not be null".into(),
            })
        }
        Some(value) => to_i64_with_control(value, control)?,
        None => lower,
    };
    super::binary::require_array_element_support(
        array,
        catalog,
        control,
        super::binary::ComparisonSupport::Equality,
        "42883",
    )?;
    let offset = usize::try_from(start.saturating_sub(lower).max(0))
        .map_err(|_| out_of_range("array position"))?;
    for (index, value) in array.elements().iter().enumerate().skip(offset) {
        if super::binary::equal_typed_values_with_enum_catalog(&args[1], value, control, catalog)? {
            return inline(
                i64::try_from(index)
                    .ok()
                    .and_then(|index| lower.checked_add(index))
                    .map(Value::Int)
                    .unwrap_or(Value::Null),
                control,
            );
        }
    }
    inline(Value::Null, control)
}

pub(in crate::expr) fn contains_null(
    array: &ArrayValue,
    control: &ProductionControl<'_>,
) -> Result<bool> {
    for value in array.elements() {
        control.check()?;
        if matches!(value, Value::Null) {
            return Ok(true);
        }
    }
    Ok(false)
}

#[derive(Clone, Copy)]
enum ArrayOrder {
    Reverse,
    Sort { declared_json: bool },
}

fn reordered(
    order: ArrayOrder,
    args: &[Value],
    control: &ProductionControl<'_>,
    catalog: Option<&dyn super::SQLValueCatalog>,
) -> Result<Produced<Value>> {
    if matches!(order, ArrayOrder::Reverse) {
        require_arity("array_reverse", args, 1)?;
    } else if !(1..=3).contains(&args.len()) {
        return Err(SQLError::TypeMismatch(
            "array_sort takes 1 to 3 args".into(),
        ));
    }
    if args.iter().any(|arg| matches!(arg, Value::Null)) {
        return inline(Value::Null, control);
    }
    let Some(array) = args[0].array_view() else {
        let name = match order {
            ArrayOrder::Reverse => "array_reverse",
            ArrayOrder::Sort { .. } => "array_sort",
        };
        return Err(not_an_array(name, &args[0]));
    };
    let elements = match order {
        ArrayOrder::Reverse => copy_elements(array.elements().iter().rev(), control)?,
        ArrayOrder::Sort { declared_json } => {
            let descending =
                boolean_option(args.get(1), "array_sort: descending")?.unwrap_or(false);
            let nulls_first =
                boolean_option(args.get(2), "array_sort: nulls_first")?.unwrap_or(descending);
            order::sorted_elements(
                array,
                descending,
                nulls_first,
                declared_json,
                control,
                catalog,
            )?
        }
    };
    let output = finish_array(
        ArrayValue::with_lower_bounds_with_control(
            elements,
            bounds(array.lower_bounds(), control)?,
            control,
        )?,
        control,
        || SQLError::Internal("array reorder changed dimensions".into()),
    )?;
    preserve_polymorphic_array_type(&args[0], output, control)
}

pub(in crate::expr) fn preserve_polymorphic_array_type(
    source: &Value,
    output: Produced<Value>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if let Value::Array(source) = source {
        let (Value::Array(array), memory) = output.into_parts() else {
            return Err(SQLError::Internal(
                "array function returned a non-array".into(),
            ));
        };
        return Ok(control.finish(
            Value::Array(array.with_element_type_oid(source.element_type_oid())),
            memory,
        )?);
    }
    let Value::LegacyVector(source) = source else {
        return Ok(output);
    };
    let (Value::Array(array), memory) = output.into_parts() else {
        return Err(SQLError::Internal(
            "array function returned a non-array".into(),
        ));
    };
    let array = control.finish(array, memory)?;
    let vector =
        uqa_core::LegacyVectorValue::try_from_array_with_control(source.kind(), array, control)?
            .ok_or_else(|| {
                SQLError::Internal("array function changed legacy vector element type".into())
            })?;
    let (vector, memory) = vector.into_parts();
    Ok(control.finish(Value::LegacyVector(vector), memory)?)
}

fn boolean_option(value: Option<&Value>, label: &str) -> Result<Option<bool>> {
    match value {
        None => Ok(None),
        Some(Value::Bool(value)) => Ok(Some(*value)),
        Some(other) => Err(SQLError::TypeMismatch(format!(
            "{label} must be boolean, got {other:?}"
        ))),
    }
}

fn copy_into<'a>(
    values: impl IntoIterator<Item = &'a Value>,
    output: &mut ProductionVec<'_, Value>,
    control: &ProductionControl<'_>,
) -> Result<()> {
    for value in values {
        output.push_produced(control.copy_value(value)?)?;
    }
    Ok(())
}

fn copy_elements<'a>(
    values: impl IntoIterator<Item = &'a Value>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<Value>>> {
    let mut output = ProductionVec::new(*control);
    copy_into(values, &mut output, control)?;
    Ok(output.finish()?)
}

fn bounds(values: &[i32], control: &ProductionControl<'_>) -> Result<Produced<Vec<i32>>> {
    let mut output = ProductionVec::new(*control);
    for value in values {
        output.push_copy(*value)?;
    }
    Ok(output.finish()?)
}

fn list(
    elements: Produced<Vec<Value>>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let (elements, memory) = elements.into_parts();
    Ok(control.finish(Value::List(elements), memory)?)
}

fn finish_array(
    array: Option<Produced<ArrayValue>>,
    control: &ProductionControl<'_>,
    invalid: impl FnOnce() -> SQLError,
) -> Result<Produced<Value>> {
    let (array, memory) = array.ok_or_else(invalid)?.into_parts();
    Ok(control.finish(Value::Array(array), memory)?)
}

fn rebuild_array(
    original: &ArrayValue,
    elements: Produced<Vec<Value>>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let rebuilt = if elements.is_empty() || original.dimensions().is_empty() {
        ArrayValue::try_new_with_control(elements, control)?
    } else {
        ArrayValue::with_lower_bounds_with_control(
            elements,
            bounds(original.lower_bounds(), control)?,
            control,
        )?
    };
    let output = finish_array(rebuilt, control, || {
        SQLError::TypeMismatch("array dimensions do not match".into())
    })?;
    let (Value::Array(array), memory) = output.into_parts() else {
        unreachable!();
    };
    Ok(control.finish(
        Value::Array(array.with_element_type_oid(original.element_type_oid())),
        memory,
    )?)
}

fn concatenate(
    left: &ArrayValue,
    right: &ArrayValue,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    if matches!((left.element_type_oid(), right.element_type_oid()), (Some(left), Some(right)) if left != right)
    {
        return Err(SQLError::Routine {
            sqlstate: "42804".into(),
            message: "cannot concatenate arrays of different element types".into(),
        });
    }
    if left.dimensions().is_empty() {
        return rebuild_array(right, copy_elements(right.elements(), control)?, control);
    }
    if right.dimensions().is_empty() {
        return rebuild_array(left, copy_elements(left.elements(), control)?, control);
    }
    let mut elements = ProductionVec::new(*control);
    let lower_bounds = if left.dimensions().len() == right.dimensions().len() {
        if left.dimensions().get(1..) != right.dimensions().get(1..)
            || left.lower_bounds().get(1..) != right.lower_bounds().get(1..)
        {
            return Err(incompatible_array_concat(Some(
                "Arrays with differing element dimensions are not compatible for concatenation."
                    .into(),
            )));
        }
        copy_into(left.elements(), &mut elements, control)?;
        copy_into(right.elements(), &mut elements, control)?;
        left.lower_bounds()
    } else if left.dimensions().len() + 1 == right.dimensions().len() {
        if left.dimensions() != &right.dimensions()[1..]
            || left.lower_bounds() != &right.lower_bounds()[1..]
        {
            return Err(incompatible_array_concat(Some(
                "Arrays with differing dimensions are not compatible for concatenation.".into(),
            )));
        }
        elements.push_produced(list(copy_elements(left.elements(), control)?, control)?)?;
        copy_into(right.elements(), &mut elements, control)?;
        right.lower_bounds()
    } else if left.dimensions().len() == right.dimensions().len() + 1 {
        if &left.dimensions()[1..] != right.dimensions()
            || &left.lower_bounds()[1..] != right.lower_bounds()
        {
            return Err(incompatible_array_concat(Some(
                "Arrays with differing dimensions are not compatible for concatenation.".into(),
            )));
        }
        copy_into(left.elements(), &mut elements, control)?;
        elements.push_produced(list(copy_elements(right.elements(), control)?, control)?)?;
        left.lower_bounds()
    } else {
        return Err(incompatible_array_concat(Some(format!(
            "Arrays of {} and {} dimensions are not compatible for concatenation.",
            left.dimensions().len(),
            right.dimensions().len(),
        ))));
    };
    let output = finish_array(
        ArrayValue::with_lower_bounds_with_control(
            elements.finish()?,
            bounds(lower_bounds, control)?,
            control,
        )?,
        control,
        || incompatible_array_concat(None),
    )?;
    let (Value::Array(array), memory) = output.into_parts() else {
        unreachable!();
    };
    Ok(control.finish(
        Value::Array(
            array.with_element_type_oid(left.element_type_oid().or(right.element_type_oid())),
        ),
        memory,
    )?)
}

fn incompatible_array_concat(detail: Option<String>) -> SQLError {
    SQLError::Diagnostic {
        sqlstate: "2202E".into(),
        message: "cannot concatenate incompatible arrays".into(),
        detail,
        hint: None,
    }
}

fn flatten_elements(
    elements: &[Value],
    output: &mut ProductionVec<'_, Value>,
    control: &ProductionControl<'_>,
) -> Result<()> {
    for element in elements {
        control.check()?;
        if let Value::List(nested) = element {
            flatten_elements(nested, output, control)?;
        } else {
            output.push_produced(control.copy_value(element)?)?;
        }
    }
    Ok(())
}

fn not_an_array(function: &str, value: &Value) -> SQLError {
    SQLError::TypeMismatch(format!("{function}: not an array {value:?}"))
}

#[cfg(test)]
mod tests;
