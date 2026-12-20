//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Text input for the numeric arrays emitted by VECTOR and TENSOR output.

use super::{Produced, ProductionControl, ProductionVec, Result, SQLError, Value};
use crate::expr::vector_element_with_control;
use uqa_core::json::{JSONReadError, JSONReader, JSONToken};

pub(super) fn vector(text: &str, control: &ProductionControl<'_>) -> Result<Produced<Vec<f32>>> {
    let mut reader = start(text, 1, control)?;
    let values = elements(&mut reader, control)?;
    end(&mut reader)?;
    Ok(values)
}

pub(super) fn tensor(
    text: &str,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<Vec<f32>>>> {
    let mut reader = start(text, 2, control)?;
    let mut rows = ProductionVec::new(*control);
    loop {
        match next(&mut reader)? {
            Some(JSONToken::StartArray) => rows.push_produced(elements(&mut reader, control)?)?,
            Some(JSONToken::EndArray) => break,
            _ => return Err(invalid()),
        }
    }
    end(&mut reader)?;
    Ok(rows.finish()?)
}

fn elements(
    reader: &mut JSONReader<'_, '_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<f32>>> {
    let mut values = ProductionVec::new(*control);
    loop {
        match next(reader)? {
            Some(JSONToken::Number(text)) => {
                let value = Value::Float(text.parse().map_err(|_| invalid())?);
                values.push_copy(vector_element_with_control(&value, control)?)?;
            }
            Some(JSONToken::EndArray) => return Ok(values.finish()?),
            _ => return Err(invalid()),
        }
    }
}

fn start<'a, 'c>(
    text: &'a str,
    depth: usize,
    control: &ProductionControl<'c>,
) -> Result<JSONReader<'a, 'c>> {
    let mut reader = JSONReader::with_control(text, control).with_depth_limit(depth);
    if next(&mut reader)? != Some(JSONToken::StartArray) {
        return Err(invalid());
    }
    Ok(reader)
}

fn end(reader: &mut JSONReader<'_, '_>) -> Result<()> {
    if next(reader)?.is_some() {
        return Err(invalid());
    }
    Ok(())
}

fn next<'a>(reader: &mut JSONReader<'a, '_>) -> Result<Option<JSONToken<'a>>> {
    match reader.next_event() {
        Ok(event) => Ok(event.map(|event| event.token)),
        Err(JSONReadError::Memory(error)) => Err(error.into()),
        Err(JSONReadError::Cancelled(error)) => Err(error.into()),
        Err(JSONReadError::InvalidJson | JSONReadError::Malformed { .. }) => Err(invalid()),
    }
}

fn invalid() -> SQLError {
    SQLError::Routine {
        sqlstate: "22P02".into(),
        message: "invalid numeric array text for vector or tensor".into(),
    }
}
