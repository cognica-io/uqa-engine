//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Typed atoms and generic tagged content retain their distinct public Serde representations.

use super::{
    cursor::{Cursor, Raw},
    decode_json_string_from, invalid, AsyncImageInput, Budgeted, JsonToken, Result,
};
use serde::de::{
    value::{BoolDeserializer, MapAccessDeserializer, MapDeserializer, StrDeserializer},
    DeserializeOwned,
};
use uqa_core::{
    json::{copy_json_number_with_work, IntegerToken, JsonScalarProtocol},
    memory::ProductionControl,
};

pub(super) fn is_map(text: &str) -> bool {
    IntegerToken::from_lexeme(text.as_bytes()).is_none()
}

pub(super) async fn atom<T: DeserializeOwned>(
    raw: Raw<'_>,
    work: &mut AsyncImageInput<'_>,
) -> Result<T> {
    let mut cursor = Cursor::scalar(raw, work)?;
    let value = match cursor.next(work).await?.token {
        JsonToken::Bool(value) => T::deserialize(BoolDeserializer::<serde_json::Error>::new(value)),
        JsonToken::Number(bytes) => IntegerToken::from_lexeme(bytes)
            .ok_or_else(invalid)?
            .deserialize(),
        JsonToken::String(bytes) => {
            let text = decode_json_string_from(bytes, work).await?;
            T::deserialize(StrDeserializer::<serde_json::Error>::new(&text))
        }
        JsonToken::StartObject => {
            let JsonToken::Key(bytes) = cursor.next(work).await?.token else {
                return Err(invalid());
            };
            let key = decode_json_string_from(bytes, work).await?;
            if cursor.next(work).await?.token != JsonToken::Null
                || cursor.next(work).await?.token != JsonToken::EndObject
            {
                return Err(invalid());
            }
            T::deserialize(MapAccessDeserializer::new(MapDeserializer::<
                _,
                serde_json::Error,
            >::new(
                [(key.as_str(), ())].into_iter(),
            )))
        }
        _ => return Err(invalid()),
    }
    .map_err(|_| invalid())?;
    cursor.end(work).await?;
    Ok(value)
}

/// Observe the generic number's map key through the public visitor protocol, without naming dependency-private fields.
pub(super) async fn key(work: &mut AsyncImageInput<'_>) -> Result<Budgeted<String>> {
    Ok(work
        .copy_text(JsonScalarProtocol::installed().number)
        .await?)
}

/// Generic raw numeric content preserves mantissa digits and normalizes only exponent spelling.
pub(super) async fn text(value: &str, work: &mut AsyncImageInput<'_>) -> Result<Budgeted<String>> {
    let control = ProductionControl::new(work.memory, work.cancellation, work.cancellation);
    copy_json_number_with_work(value.as_bytes(), &control, work).await
}
