//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use crate::error::{Result, SQLError};
use uqa_core::{memory::ProductionControl, Value};
pub fn vector_items(v: &Value) -> Result<&[Value]> {
    match v {
        Value::List(items) => Ok(items.as_slice()),
        Value::Array(array) if array.dimensions().len() <= 1 => Ok(array.elements()),
        Value::Array(array) => Err(SQLError::TypeMismatch(format!(
            "expected one-dimensional vector input, got {} dimensions",
            array.dimensions().len()
        ))),
        other => Err(SQLError::TypeMismatch(format!(
            "expected vector (numeric array), got {other:?}"
        ))),
    }
}

pub fn vector_element(item: &Value) -> Result<f32> {
    vector_element_with_control(item, &ProductionControl::uncontrolled())
}

pub fn vector_element_with_control(item: &Value, control: &ProductionControl<'_>) -> Result<f32> {
    control.check()?;
    match item {
        Value::Float(f) => numeric_f64_to_f32(*f, item),
        Value::Int(i) => Ok(*i as f32),
        Value::Decimal(d) => numeric_f64_to_f32(
            d.to_f64_with_control(control)?.ok_or_else(|| {
                SQLError::TypeMismatch(format!("vector element must fit f32, got {item:?}"))
            })?,
            item,
        ),
        other => Err(SQLError::TypeMismatch(format!(
            "vector element must be numeric, got {other:?}"
        ))),
    }
}

pub fn numeric_f64_to_f32(value: f64, source: &Value) -> Result<f32> {
    if !value.is_finite() || value < -f64::from(f32::MAX) || value > f64::from(f32::MAX) {
        return Err(SQLError::TypeMismatch(format!(
            "vector element must be finite and fit f32, got {source:?}"
        )));
    }
    Ok(value as f32)
}

pub fn tensor_items(v: &Value) -> Result<&[Value]> {
    match v {
        Value::List(items) => Ok(items.as_slice()),
        Value::Array(array) if array.dimensions().is_empty() || array.dimensions().len() == 2 => {
            Ok(array.elements())
        }
        Value::Array(array) => Err(SQLError::TypeMismatch(format!(
            "expected two-dimensional tensor input, got {} dimensions",
            array.dimensions().len()
        ))),
        other => Err(SQLError::TypeMismatch(format!(
            "expected tensor (array of numeric arrays), got {other:?}"
        ))),
    }
}
