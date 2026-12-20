//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{JsonDocument, Value};
use crate::{
    json::{
        copy_json_number_with_work, decode_json_string_with_work, read_json_number_text,
        JSONReadError, JSONReadWork, JSONReader, JSONToken, JsonDiagnostic, JsonInputError,
        JsonScalarProtocol,
    },
    memory::{Budgeted, BudgetedVec, MapKeyInput, OwnedMap, ProductionControl},
};
use std::{cmp::Ordering, future::Future, pin::Pin};

type Result<T> = std::result::Result<T, JsonInputError>;
type Token<'a> = JSONToken<'a, &'a [u8]>;

pub(super) async fn map<W: JSONReadWork<Error = JSONReadError>>(
    document: &mut JsonDocument,
    reader: &mut JSONReader<'_, '_>,
    control: &ProductionControl<'_>,
    work: &mut W,
    protocol: JsonScalarProtocol,
) -> Result<usize> {
    if !matches!(
        reader
            .next_step(work, false)
            .await
            .map_err(|error| JsonInputError::from_reader(reader, error))?,
        crate::json::ReadStep::Value
    ) {
        return Err(JsonInputError::Invalid);
    }
    if reader.peek() != Some(b'{') {
        return Err(reader
            .type_error_with_work("a map", control, work)
            .await
            .map_err(|error| JsonInputError::from_reader(reader, error))?
            .into());
    }
    let token = reader
        .value(work, false)
        .await
        .map_err(|error| JsonInputError::from_reader(reader, error))?
        .token;
    if !matches!(token, JSONToken::StartObject) {
        return Err(JsonInputError::Invalid);
    }
    let mut fields = OwnedMap::new();
    loop {
        let token = next(reader, work).await?;
        let JSONToken::Key(encoded) = token else {
            return if matches!(token, JSONToken::EndObject) {
                document.insert(Value::Object(fields))
            } else {
                Err(JsonInputError::Invalid)
            };
        };
        let name = decode_json_string_with_work(encoded, control, work)
            .await?
            .into_budgeted()
            .unwrap_or_else(|_| unreachable!("admitted map key"));
        let child = value(document, reader, control, work, protocol).await?;
        let previous = fields
            .insert_admitted_key_from(name, child, &mut Comparison { control, work })
            .await?;
        if let Some(previous) = previous {
            document.retire(previous, control, work).await?;
        }
    }
}

enum Frame {
    Array(BudgetedVec<usize>),
    Object {
        fields: OwnedMap<String, usize>,
        key: Option<Budgeted<String>>,
    },
    Scalar {
        number: bool,
    },
}

pub(super) async fn text<W: JSONReadWork<Error = JSONReadError>>(
    document: &mut JsonDocument,
    bytes: &[u8],
    control: &ProductionControl<'_>,
    work: &mut W,
    protocol: JsonScalarProtocol,
) -> Result<usize> {
    let mut reader = JSONReader::from_slice_with_control(bytes, control);
    let root = value(document, &mut reader, control, work, protocol).await?;
    if reader
        .next_event_with_work(work)
        .await
        .map_err(|error| JsonInputError::from_reader(&reader, error))?
        .is_some()
    {
        return Err(JsonInputError::Invalid);
    }
    Ok(root)
}

async fn value<W: JSONReadWork<Error = JSONReadError>>(
    document: &mut JsonDocument,
    reader: &mut JSONReader<'_, '_>,
    control: &ProductionControl<'_>,
    work: &mut W,
    protocol: JsonScalarProtocol,
) -> Result<usize> {
    let memory = control.budget().expect("admitted JSON document");
    let mut frames = BudgetedVec::new(memory);
    loop {
        control.check().map_err(JSONReadError::from)?;
        let token = next(reader, work).await?;
        let completed = if let Some(Frame::Scalar { number }) = frames.last() {
            let index = scalar(document, reader, token, *number, control, work, protocol).await?;
            frames.pop();
            Some(index)
        } else {
            match token {
                JSONToken::StartArray => {
                    crate::json::value::generic_container_depth(reader)?;
                    frames.push(Frame::Array(BudgetedVec::new(memory)))?;
                    None
                }
                JSONToken::StartObject => {
                    crate::json::value::generic_container_depth(reader)?;
                    frames.push(Frame::Object {
                        fields: OwnedMap::new(),
                        key: None,
                    })?;
                    None
                }
                JSONToken::Key(encoded) => {
                    let name = decode_json_string_with_work(encoded, control, work)
                        .await?
                        .into_budgeted()
                        .unwrap_or_else(|_| unreachable!("admitted JSON key"));
                    let frame = frames.last_mut().ok_or(JsonInputError::Invalid)?;
                    let Frame::Object { fields, key } = frame else {
                        return Err(JsonInputError::Invalid);
                    };
                    if fields.is_empty()
                        && (name.as_str() == protocol.number || name.as_str() == protocol.raw)
                    {
                        *frame = Frame::Scalar {
                            number: name.as_str() == protocol.number,
                        };
                    } else {
                        *key = Some(name);
                    }
                    None
                }
                JSONToken::EndArray => {
                    let Some(Frame::Array(items)) = frames.pop() else {
                        return Err(JsonInputError::Invalid);
                    };
                    Some(document.insert(Value::Array(items))?)
                }
                JSONToken::EndObject => {
                    let Some(Frame::Object { fields, key: None }) = frames.pop() else {
                        return Err(JsonInputError::Invalid);
                    };
                    Some(document.insert(Value::Object(fields))?)
                }
                JSONToken::Null => Some(document.insert(Value::Null)?),
                JSONToken::Bool(value) => Some(document.insert(Value::Boolean(value))?),
                JSONToken::String(encoded) => Some(
                    document.insert(Value::String(
                        decode_json_string_with_work(encoded, control, work)
                            .await?
                            .into_budgeted()
                            .unwrap_or_else(|_| unreachable!("admitted JSON string")),
                    ))?,
                ),
                JSONToken::Number(bytes) => Some(document.insert(Value::Number(
                    copy_json_number_with_work(bytes, control, work).await?,
                ))?),
            }
        };
        if let Some(index) = completed {
            match frames.last_mut() {
                Some(Frame::Array(items)) => items.push(index)?,
                Some(Frame::Object { fields, key }) => {
                    let key = key.take().ok_or(JsonInputError::Invalid)?;
                    let previous = fields
                        .insert_admitted_key_from(key, index, &mut Comparison { control, work })
                        .await?;
                    if let Some(previous) = previous {
                        document.retire(previous, control, work).await?;
                    }
                }
                Some(Frame::Scalar { .. }) => return Err(JsonInputError::Invalid),
                None => return Ok(index),
            }
        }
    }
}

async fn scalar<W: JSONReadWork<Error = JSONReadError>>(
    document: &mut JsonDocument,
    reader: &mut JSONReader<'_, '_>,
    token: Token<'_>,
    number: bool,
    control: &ProductionControl<'_>,
    work: &mut W,
    protocol: JsonScalarProtocol,
) -> Result<usize> {
    let JSONToken::String(encoded) = token else {
        return Err(JsonDiagnostic::invalid_type_with_work(
            token,
            reader.position(),
            if number {
                "string containing a number"
            } else {
                "raw value"
            },
            control,
            work,
        )
        .await?
        .into());
    };
    let text = decode_json_string_with_work(encoded, control, work).await?;
    let scalar_error = |error| crate::json::value::scalar_error(error, reader.position());
    let index = if number {
        read_json_number_text(&text, control, &mut crate::json::work::InputWork(work))
            .await
            .map_err(scalar_error)?;
        document.insert(Value::Number(
            copy_json_number_with_work(text.as_bytes(), control, work).await?,
        ))?
    } else {
        raw(document, &text, *control, work, protocol)?
            .await
            .map_err(scalar_error)?
    };
    reader
        .finish_scalar_object(work)
        .await
        .map_err(|error| JsonInputError::from_reader(reader, error))?;
    Ok(index)
}

async fn next<'a, W: JSONReadWork<Error = JSONReadError>>(
    reader: &mut JSONReader<'a, '_>,
    work: &mut W,
) -> Result<Token<'a>> {
    reader
        .next_event_with_work(work)
        .await
        .map_err(|error| JsonInputError::from_reader(reader, error))?
        .map(|event| event.token)
        .ok_or(JsonInputError::Invalid)
}

type Raw<'a> = Budgeted<Pin<Box<dyn Future<Output = Result<usize>> + Send + 'a>>>;
fn raw<'a, W: JSONReadWork<Error = JSONReadError> + 'a>(
    document: &'a mut JsonDocument,
    text: &'a str,
    control: ProductionControl<'a>,
    work: &'a mut W,
    protocol: JsonScalarProtocol,
) -> Result<Raw<'a>> {
    let future = async move {
        crate::json::validate_raw_json_text(
            text,
            &control,
            &mut crate::json::work::InputWork(work),
            crate::json::JsonPosition::unlocated(),
        )
        .await?;
        self::text(document, text.as_bytes(), &control, work, protocol).await
    };
    let memory = control
        .budget()
        .expect("admitted JSON raw value")
        .reserve(size_of_val(&future))?;
    Ok(Budgeted::new(Box::pin(future), memory))
}

pub(super) struct Comparison<'a, 'c, W> {
    pub(super) control: &'a ProductionControl<'c>,
    pub(super) work: &'a mut W,
}
impl<W: JSONReadWork<Error = JSONReadError>> MapKeyInput<String> for Comparison<'_, '_, W> {
    type Error = JsonInputError;
    async fn checkpoint(&mut self) -> Result<()> {
        self.control.check().map_err(JSONReadError::from)?;
        self.work.checkpoint().await?;
        Ok(())
    }
    async fn compare(&mut self, query: &String, stored: &String) -> Result<Ordering> {
        for (left, right) in query
            .as_bytes()
            .chunks(4096)
            .zip(stored.as_bytes().chunks(4096))
        {
            self.checkpoint().await?;
            let order = left.cmp(right);
            if order != Ordering::Equal {
                return Ok(order);
            }
        }
        Ok(query.len().cmp(&stored.len()))
    }
}
