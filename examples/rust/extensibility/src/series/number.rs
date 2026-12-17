//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Share the rational SQL codec with typed model fields. Each record
//! retains its format, and every retained buffer charges the invocation.

use super::{
    codec::{value_bound, KEY_BYTES, VALUE_KEY_BYTES},
    layout::{BATCH_BYTES, EXACT},
    ModelControl, ModelError, ModelResult, Value,
};
use crate::rational;
use uqa_core::{
    memory::{BudgetedSmallVec, BudgetedVec},
    DecimalValue,
};
use uqa_engine::extensions::{models::ModelFormatID, TypeError};

// Each row stages the entity, both index entries and the count together.
// Bound the two variable portions independently inside that single batch.
pub(super) const MAX_PART: usize = BATCH_BYTES as usize / 4;
pub(super) const MAX_KEY: usize = MAX_PART + KEY_BYTES;
pub(super) type Bytes = BudgetedSmallVec<[u8; VALUE_KEY_BYTES]>;

pub(super) fn bytes(input: &[u8], control: &ModelControl) -> ModelResult<Bytes> {
    let mut bytes = Bytes::new(control.memory());
    append(&mut bytes, input)?;
    Ok(bytes)
}

pub(super) fn append(bytes: &mut Bytes, input: &[u8]) -> ModelResult<()> {
    bytes.reserve(input.len())?;
    for &byte in input {
        bytes.push(byte)?;
    }
    Ok(())
}

fn exact_order(data: &[u8], control: &ModelControl) -> ModelResult<Bytes> {
    let mut bytes = Bytes::new(control.memory());
    rational::order::encode(data, &control.production(), |byte| {
        if bytes.len() >= MAX_PART {
            return Err(TypeError::Invalid("rational sample index key too large"));
        }
        bytes.push(byte)?;
        Ok(())
    })?;
    Ok(bytes)
}

pub(super) fn bound(
    format: ModelFormatID,
    value: &Value,
    control: &ModelControl,
) -> ModelResult<Bytes> {
    match value {
        Value::Extension(value) if format == EXACT => exact_order(value.payload(), control),
        Value::Float(value) if format != EXACT && value.is_finite() => {
            bytes(&value_bound(*value), control)
        }
        _ => Err(ModelError::Invalid("invalid value bound")),
    }
}

pub(super) enum Number {
    Binary(f64),
    Exact(BudgetedVec<u8>),
}

impl Number {
    pub fn input(text: &str, format: ModelFormatID, control: &ModelControl) -> ModelResult<Self> {
        if format != EXACT {
            return text
                .parse()
                .map(Self::Binary)
                .map_err(|_| ModelError::Invalid("expected binary64 sample"));
        }
        let _memory = control.memory().reserve(text.len())?;
        let literal: String = serde_json::from_str(text)
            .map_err(|_| ModelError::Invalid("expected rational string"))?;
        let mut frame = BudgetedVec::new(control.memory());
        rational::parse(&literal, &control.production(), |part| {
            Ok(frame.extend_from_slice(part)?)
        })?;
        Self::exact(frame)
    }

    fn exact(frame: BudgetedVec<u8>) -> ModelResult<Self> {
        if frame.len() > MAX_PART {
            return Err(ModelError::Limit("rational sample too large"));
        }
        Ok(Self::Exact(frame))
    }

    pub fn decode<'a>(
        format: ModelFormatID,
        payload: &'a [u8],
        control: &ModelControl,
    ) -> ModelResult<(Self, &'a [u8])> {
        if format == EXACT {
            let rest =
                rational::validated_prefix(payload, &control.production()).map_err(|error| {
                    match error {
                        TypeError::Memory(_) | TypeError::Cancelled(_) => ModelError::from(error),
                        _ => ModelError::Corrupt("invalid rational sample"),
                    }
                })?;
            let mut frame = BudgetedVec::new(control.memory());
            frame.extend_from_slice(&payload[..payload.len() - rest.len()])?;
            Ok((Self::exact(frame)?, rest))
        } else {
            let (number, rest) = payload
                .split_first_chunk()
                .ok_or(ModelError::Corrupt("truncated sample"))?;
            let value = f64::from_be_bytes(*number);
            if !value.is_finite() {
                return Err(ModelError::Corrupt("non-finite sample"));
            }
            Ok((Self::Binary(value), rest))
        }
    }

    pub fn order(&self, control: &ModelControl) -> ModelResult<Bytes> {
        match self {
            Self::Binary(number) if number.is_finite() => bytes(&value_bound(*number), control),
            Self::Binary(_) => Err(ModelError::Invalid("non-finite sample")),
            Self::Exact(frame) => exact_order(frame, control),
        }
    }

    pub fn payload(&self, format: ModelFormatID, control: &ModelControl) -> ModelResult<Bytes> {
        match self {
            Self::Binary(number) if format != EXACT => bytes(&number.to_be_bytes(), control),
            Self::Exact(frame) if format == EXACT => bytes(frame, control),
            _ => Err(ModelError::Protocol(
                "sample type does not match storage format",
            )),
        }
    }
    pub fn output(&self, control: &ModelControl) -> ModelResult<Value> {
        match self {
            Self::Binary(x) => Ok(Value::Float(*x)),
            Self::Exact(data) => control.output_value(rational::TYPE, rational::FORMAT, data),
        }
    }
    pub fn upgrade(self, target: ModelFormatID, control: &ModelControl) -> ModelResult<Self> {
        let Self::Binary(value) = self else {
            return Ok(self);
        };
        if target != EXACT {
            return Ok(self);
        }
        let production = control.production();
        let exact = DecimalValue::from_f64_exact_with_control(value, &production)?;
        let text = exact.to_canonical_string_with_control(&production)?;
        let (whole, fraction) = text.split_once('.').unwrap_or((&text, ""));
        let mut numerator = BudgetedVec::new(control.memory());
        numerator.extend_from_slice(whole.as_bytes())?;
        numerator.extend_from_slice(fraction.as_bytes())?;
        let mut denominator = BudgetedVec::new(control.memory());
        denominator.push(b'1')?;
        for _ in 0..fraction.len() {
            denominator.push(b'0')?;
        }
        let mut frame = BudgetedVec::new(control.memory());
        rational::encode(
            str::from_utf8(&numerator).expect("decimal coefficient"),
            str::from_utf8(&denominator).expect("power of ten"),
            &production,
            |part| Ok(frame.extend_from_slice(part)?),
        )?;
        Self::exact(frame)
    }
}
