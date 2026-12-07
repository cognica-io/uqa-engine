//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Raw values borrow one complete span without changing the enclosing typed grammar.

use super::{
    Frame, JsonDiagnostic, JsonPosition, JsonReadError, JsonReadWork, JsonReader, JsonSyntaxKind,
    JsonToken,
};
use crate::memory::ProductionControl;

#[derive(Clone, Copy, PartialEq, Eq)]
enum Span {
    Typed,
    RawValue,
    ScalarText,
}

/// A string supplied to the raw scalar representation must contain exactly one
/// complete raw value before the generic decoder interprets its contents.
pub async fn validate_raw_json_text<W: JsonReadWork>(
    text: &str,
    control: &ProductionControl<'_>,
    work: &mut W,
    position: JsonPosition,
) -> Result<(), W::Error>
where
    W::Error: From<JsonDiagnostic>,
{
    let whitespace = [' ', '\n', '\t', '\r'];
    if text.starts_with(whitespace) || text.ends_with(whitespace) {
        return Err(JsonDiagnostic::message(
            "RawValue has leading or trailing whitespace",
            position,
        )
        .into());
    }
    let mut reader = JsonReader::with_control(text, control);
    reader
        .value_span(work, Span::ScalarText)
        .await
        .map_err(|error| {
            reader
                .syntax_error()
                .map_or(error, |cause| JsonDiagnostic::from(cause).into())
        })?;
    reader.next_event_with_work(work).await.map_err(|error| {
        reader
            .syntax_error()
            .map_or(error, |cause| JsonDiagnostic::from(cause).into())
    })?;
    Ok(())
}

fn is_raw_key(quoted: &[u8], expected: &str) -> bool {
    let contents = &quoted[1..quoted.len() - 1];
    let mut offset = 0;
    for character in expected.chars() {
        if contents.get(offset) == Some(&b'\\') {
            offset += 1;
            if super::string::escaped_character(contents, &mut offset) != Some(character) {
                return false;
            }
        } else {
            let mut bytes = [0; 4];
            let literal = character.encode_utf8(&mut bytes).as_bytes();
            if !contents[offset..].starts_with(literal) {
                return false;
            }
            offset += literal.len();
        }
    }
    offset == contents.len()
}

impl<'a> JsonReader<'a, '_> {
    /// Locate one original raw value through the same retained grammar and work channel. Escapes are checked without interpreting surrogate pairs, and raw nesting has no typed-value depth limit. The next ordinary event retains the reader's original string and depth policies. The span excludes surrounding whitespace and borrows the source without allocation or reserialization.
    pub async fn read_raw_value_with_work<W: JsonReadWork>(
        &mut self,
        work: &mut W,
    ) -> Result<&'a [u8], W::Error> {
        self.value_span(work, Span::RawValue).await
    }

    /// Borrow a complete value using the reader's ordinary event rules, including strict strings and its configured depth limit. Unlike raw descriptor input, typed numeric and delimiter diagnostics remain unchanged.
    pub async fn read_value_span_with_work<W: JsonReadWork>(
        &mut self,
        work: &mut W,
    ) -> Result<&'a [u8], W::Error> {
        self.value_span(work, Span::Typed).await
    }

    async fn value_span<W: JsonReadWork>(
        &mut self,
        work: &mut W,
        kind: Span,
    ) -> Result<&'a [u8], W::Error> {
        let raw = kind != Span::Typed;
        let first = self
            .next_event_with_policy(work, raw)
            .await?
            .ok_or(JsonReadError::InvalidJson)?;
        if matches!(
            first.token,
            JsonToken::EndArray | JsonToken::EndObject | JsonToken::Key(_)
        ) {
            return Err(self.reject(JsonSyntaxKind::ExpectedValue, false).into());
        }
        let start = first.range.start;
        let mut end = first.range.end;
        let mut depth = usize::from(matches!(
            first.token,
            JsonToken::StartArray | JsonToken::StartObject
        ));
        let origin = self.position();
        let mut nested = None;
        while depth != 0 {
            let first_key = raw
                && nested.is_none()
                && matches!(self.stack.frames().last(), Some(Frame::ObjectFirst));
            let event = self
                .next_event_with_policy(work, raw)
                .await?
                .ok_or(JsonReadError::InvalidJson)?;
            end = event.range.end;
            if let JsonToken::Key(key) = event.token {
                if first_key && is_raw_key(key, super::JsonScalarProtocol::installed().raw) {
                    let position = self.position();
                    let line = position.line - origin.line + 1;
                    let column = position.column + 1 - key.len();
                    let position = JsonPosition {
                        byte_offset: event.range.start - start + 1,
                        line,
                        column: if line == 1 {
                            column - (origin.column - 1)
                        } else {
                            column
                        },
                    };
                    if kind == Span::ScalarText {
                        return Err(self
                            .reject_at(JsonSyntaxKind::NestedRawValue, position)
                            .into());
                    }
                    nested = Some(position);
                }
            }
            match event.token {
                JsonToken::StartArray | JsonToken::StartObject => depth += 1,
                JsonToken::EndArray | JsonToken::EndObject => depth -= 1,
                _ => (),
            }
        }
        // A typed RawValue first captures the complete source span. A syntax
        // failure during capture therefore precedes a nested-scalar diagnostic.
        if let Some(position) = nested {
            return Err(self
                .reject_at(JsonSyntaxKind::NestedRawValue, position)
                .into());
        }
        Ok(&self.input[start..end])
    }
}

#[cfg(test)]
mod tests;
