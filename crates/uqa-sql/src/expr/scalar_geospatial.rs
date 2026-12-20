//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Point, distance, containment, and temporal-overlap built-ins.

use super::conversion::to_f64_with_control;
use super::{point_xy, Result, SQLError, Value};
use crate::catalog::builtin_routines::POINT;
use uqa_core::memory::{Produced, ProductionControl};

const POINT_NAME: &str = POINT.name;

pub(super) fn eval_geospatial_functions_with_control(
    name: &str,
    args: &[Value],
    control: &ProductionControl<'_>,
) -> Option<Result<Produced<Value>>> {
    const NAMES: &[&str] = &[
        POINT_NAME,
        "st_distance",
        "st_within",
        "st_dwithin",
        "overlaps",
    ];
    if !NAMES.contains(&name) {
        return None;
    }
    Some((|| -> Result<Produced<Value>> {
        control.check()?;
        let value = match name {
            // -------------------------------------------------------------
            // Geospatial primitives (point, distance, within, dwithin)
            // -------------------------------------------------------------
            POINT_NAME => {
                let [x, y] = args else {
                    return Err(SQLError::BadArity {
                        name: POINT.name.into(),
                        expected: POINT.argument_types.len().to_string(),
                        actual: args.len(),
                    });
                };
                return make_point(
                    to_f64_with_control(x, control)?,
                    to_f64_with_control(y, control)?,
                    control,
                );
            }
            "st_distance" => {
                if args.len() != 2 {
                    return Err(SQLError::TypeMismatch("st_distance takes 2 args".into()));
                }
                let (x1, y1) = point_xy(&args[0], control)?;
                let (x2, y2) = point_xy(&args[1], control)?;
                Value::Float(((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt())
            }
            "st_within" | "st_dwithin" => {
                // `st_dwithin` uses the Euclidean radius semantics supported by
                // this scalar evaluator. Polygon containment is handled by the
                // spatial operator layer rather than this value-only function.
                if args.len() < 2 {
                    return Err(SQLError::TypeMismatch(format!("{name} takes 2-3 args")));
                }
                let (x1, y1) = point_xy(&args[0], control)?;
                let (x2, y2) = point_xy(&args[1], control)?;
                let d = ((x2 - x1).powi(2) + (y2 - y1).powi(2)).sqrt();
                let radius = if args.len() == 3 {
                    to_f64_with_control(&args[2], control)?
                } else {
                    0.0
                };
                Value::Bool(d <= radius)
            }
            "overlaps" => return super::time::overlaps(args, None, control),
            _ => unreachable!("function family membership was checked before dispatch"),
        };
        Ok(control.finish(value, control.empty_reservation())?)
    })())
}

pub(crate) fn make_point(
    x: f64,
    y: f64,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    // The SQL array owner treats a list as another dimension. Keep both
    // coordinates in one scalar using the round-trippable float8 format.
    let (text, memory) = pair_text(x, y, control)?.into_parts();
    Ok(control.finish(Value::Str(text), memory)?)
}

fn pair_text(x: f64, y: f64, control: &ProductionControl<'_>) -> Result<Produced<String>> {
    let x = uqa_core::format_float_pg_with_control(x, control)?;
    let y = uqa_core::format_float_pg_with_control(y, control)?;
    Ok(control.format(format_args!("({},{})", &*x, &*y))?)
}

pub(super) fn coordinates(input: &str, control: &ProductionControl<'_>) -> Result<(f64, f64)> {
    use super::floating::{parse_float, FloatWidth};
    let invalid = || SQLError::Routine {
        sqlstate: "22P02".into(),
        message: format!("invalid input syntax for type {}: \"{input}\"", POINT.name),
    };
    control.check()?;
    let pair = input.trim_ascii();
    let pair = match pair.strip_prefix('(') {
        Some(inner) => inner.strip_suffix(')').ok_or_else(invalid)?,
        None => pair,
    };
    let (x, y) = pair.split_once(',').ok_or_else(invalid)?;
    let coordinate = |s: &str| {
        parse_float(s, FloatWidth::DoublePrecision, control).map_err(|error| {
            if error.sqlstate() == Some("22P02") {
                invalid()
            } else {
                error
            }
        })
    };
    Ok((coordinate(x)?, coordinate(y)?))
}

pub(super) fn cast(value: &Value, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    let (x, y) = match value {
        Value::Str(input) | Value::FixedChar(input) => coordinates(input, control)?,
        _ => point_xy(value, control)?,
    };
    make_point(x, y, control)
}

pub(crate) fn output(value: &Value, control: &ProductionControl<'_>) -> Result<Produced<String>> {
    if let Value::Str(text) = value {
        return Ok(control.copy_text(text)?);
    }
    let (x, y) = point_xy(value, control)?;
    pair_text(x, y, control)
}

pub(crate) fn datum_bytes(
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<[u8; 2 * size_of::<f64>()]> {
    let (x, y) = point_xy(value, control)?;
    let mut bytes = [0; 2 * size_of::<f64>()];
    let (first, second) = bytes.split_at_mut(size_of::<f64>());
    first.copy_from_slice(&x.to_le_bytes());
    second.copy_from_slice(&y.to_le_bytes());
    Ok(bytes)
}

pub(crate) fn from_datum_bytes(
    bytes: &[u8; 2 * size_of::<f64>()],
    control: &ProductionControl<'_>,
) -> Result<Produced<String>> {
    let [x, y] = bytes.as_chunks::<{ size_of::<f64>() }>().0 else {
        unreachable!("two double precision coordinates")
    };
    pair_text(f64::from_le_bytes(*x), f64::from_le_bytes(*y), control)
}

#[cfg(test)]
mod tests;
