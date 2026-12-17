//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Text input for the numeric arrays emitted by VECTOR and TENSOR output.

use super::{Produced, ProductionControl, ProductionVec, Result, SQLError, Value};
use crate::expr::vector_element_with_control;
use uqa_core::json::{JsonReadError, JsonReader, JsonToken};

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
            Some(JsonToken::StartArray) => rows.push_produced(elements(&mut reader, control)?)?,
            Some(JsonToken::EndArray) => break,
            _ => return Err(invalid()),
        }
    }
    end(&mut reader)?;
    Ok(rows.finish()?)
}

fn elements(
    reader: &mut JsonReader<'_, '_>,
    control: &ProductionControl<'_>,
) -> Result<Produced<Vec<f32>>> {
    let mut values = ProductionVec::new(*control);
    loop {
        match next(reader)? {
            Some(JsonToken::Number(text)) => {
                let value = Value::Float(text.parse().map_err(|_| invalid())?);
                values.push_copy(vector_element_with_control(&value, control)?)?;
            }
            Some(JsonToken::EndArray) => return Ok(values.finish()?),
            _ => return Err(invalid()),
        }
    }
}

fn start<'a, 'c>(
    text: &'a str,
    depth: usize,
    control: &ProductionControl<'c>,
) -> Result<JsonReader<'a, 'c>> {
    let mut reader = JsonReader::with_control(text, control).with_depth_limit(depth);
    if next(&mut reader)? != Some(JsonToken::StartArray) {
        return Err(invalid());
    }
    Ok(reader)
}

fn end(reader: &mut JsonReader<'_, '_>) -> Result<()> {
    if next(reader)?.is_some() {
        return Err(invalid());
    }
    Ok(())
}

fn next<'a>(reader: &mut JsonReader<'a, '_>) -> Result<Option<JsonToken<'a>>> {
    match reader.next_event() {
        Ok(event) => Ok(event.map(|event| event.token)),
        Err(JsonReadError::Memory(error)) => Err(error.into()),
        Err(JsonReadError::Cancelled(error)) => Err(error.into()),
        Err(JsonReadError::InvalidJson | JsonReadError::Malformed { .. }) => Err(invalid()),
    }
}

fn invalid() -> SQLError {
    SQLError::Routine {
        sqlstate: "22P02".into(),
        message: "invalid numeric array text for vector or tensor".into(),
    }
}
