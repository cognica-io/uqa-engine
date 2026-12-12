//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Log positions use unsigned offsets. Numeric arithmetic rounds the resulting position once.

use super::{BinaryOp, Result, SQLError};
use uqa_core::{
    memory::{Produced, ProductionControl},
    DecimalValue, LogSequenceNumber, Value,
};

fn unsupported(message: &str) -> SQLError {
    SQLError::Routine {
        sqlstate: "0A000".into(),
        message: message.into(),
    }
}

fn range_error() -> SQLError {
    SQLError::Routine {
        sqlstate: "22023".into(),
        message: "pg_lsn out of range".into(),
    }
}

pub(super) fn from_numeric(
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    let converted;
    let number = if let Value::Decimal(number) = value {
        number
    } else {
        converted = super::conversion::to_decimal_with_control(value, control)?;
        &*converted
    };
    if number.is_nan() {
        return Err(unsupported("cannot convert NaN to pg_lsn"));
    }
    if number.is_infinite() {
        return Err(unsupported("cannot convert infinity to pg_lsn"));
    }
    let position = number
        .to_u64_rounded_with_control(control)?
        .ok_or_else(range_error)?;
    Ok(control.finish(
        Value::LogSequenceNumber(LogSequenceNumber(position)),
        control.empty_reservation(),
    )?)
}

fn integer(amount: i128, control: &ProductionControl<'_>) -> Result<Produced<Value>> {
    let (number, memory) = DecimalValue::from_i128_with_control(amount, control)?.into_parts();
    Ok(control.finish(Value::Decimal(number), memory)?)
}

pub(super) fn arithmetic(
    op: BinaryOp,
    left: &Value,
    right: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<Value>> {
    use Value::LogSequenceNumber as Position;
    let (position, delta) = match (op, left, right) {
        (BinaryOp::Subtract, Position(start), Position(end)) => {
            return integer(i128::from(start.0) - i128::from(end.0), control)
        }
        (BinaryOp::Add | BinaryOp::Subtract, Position(position), delta)
        | (BinaryOp::Add, delta, Position(position)) => (position, delta),
        _ => {
            return Err(SQLError::Internal(
                "invalid log position arithmetic operands".into(),
            ))
        }
    };
    if matches!(delta,Value::Decimal(n) if n.is_nan()) {
        return Err(unsupported(if op == BinaryOp::Add {
            "cannot add NaN to pg_lsn"
        } else {
            "cannot subtract NaN from pg_lsn"
        }));
    }
    let initial = integer(i128::from(position.0), control)?;
    let result = super::binary::decimal_arith(&initial, delta, op, control)?;
    from_numeric(&result, control)
}
