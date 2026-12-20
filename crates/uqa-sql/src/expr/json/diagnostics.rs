//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL diagnostic wording for the shared JSON reader's structural failures.

use crate::error::{Result, SQLError};
use uqa_core::{
    json::{
        JSONStringError, JsonExpected, JsonPosition, JsonReadError, JsonReader, JsonSyntaxKind,
    },
    memory::ProductionControl,
};

pub(super) fn invalid_input(
    input: &str,
    reader: &JsonReader<'_, '_>,
    control: &ProductionControl<'_>,
) -> SQLError {
    let position = reader.token_start();
    let (end, detail) = match describe(input, reader, control) {
        Err(error) => return error,
        Ok(description) => description,
    };
    SQLError::Diagnostic {
        sqlstate: "22P02".into(),
        message: "invalid input syntax for type json".into(),
        detail: Some(detail),
        hint: None,
    }
    .with_context(context(input, position, end))
}

// PostgreSQL's report_json_context measures the excerpt in bytes, starts
// it at a character boundary, and avoids replacing a short prefix by dots.
fn context(input: &str, position: JsonPosition, end: usize) -> String {
    const EXCERPT_LIMIT: usize = 50;
    const ELLIPSIS: &str = "...";
    let line = position.byte_offset - position.column;
    let end = char_boundary(input, end);
    let clipped = char_boundary(input, end.saturating_sub(EXCERPT_LIMIT - 1).max(line));
    let (prefix, start) = if clipped - line > ELLIPSIS.len() {
        (ELLIPSIS, clipped)
    } else {
        ("", line)
    };
    let suffix = match input.as_bytes().get(end) {
        None | Some(b'\n' | b'\r') => "",
        Some(_) => ELLIPSIS,
    };
    let excerpt = &input[start..end];
    format!(
        "JSON data, line {}: {prefix}{excerpt}{suffix}",
        position.line
    )
}

fn word(byte: u8) -> bool {
    byte.is_ascii_alphanumeric() || byte == b'_' || !byte.is_ascii()
}

fn describe(
    input: &str,
    reader: &JsonReader<'_, '_>,
    control: &ProductionControl<'_>,
) -> Result<(usize, String)> {
    let position = reader.token_start();
    let mut start = position.byte_offset;
    let (mut end, expected) = reader.syntax_position();
    let bytes = input.as_bytes();
    let Some(&first) = bytes.get(start) else {
        return Ok((start, "The input string ended unexpectedly.".into()));
    };
    if matches!(first, b'{' | b'}' | b'[' | b']' | b':' | b',') {
        return Ok((start + 1, unexpected_token(expected, &input[start..=start])));
    }
    // A structural rejection (such as a missing colon) precedes lexical
    // consumption. Ask the same reader for just the unexpected token.
    if start == end && matches!(first, b'"' | b'-' | b'0'..=b'9') {
        let mut token = JsonReader::with_control(&input[start..], control)
            .with_string_policy(reader.string_policy());
        match token.next_event() {
            Ok(Some(event)) => {
                end = start + event.range.end;
                if first == b'"' || !bytes.get(end).is_some_and(|&byte| word(byte)) {
                    return Ok((end, unexpected_token(expected, &input[start..end])));
                }
            }
            Err(JsonReadError::Cancelled(error)) => return Err(error.into()),
            Err(JsonReadError::Memory(error)) => return Err(error.into()),
            _ => {
                end = start + token.position().byte_offset;
                if let Some(description) = string_error(input, position, &token, start)? {
                    return Ok(description);
                }
            }
        }
    }
    if first == b'"' {
        if let Some(description) = string_error(input, position, reader, 0)? {
            return Ok(description);
        }
    } else if word(first) || first == b'-' {
        // A valid keyword or number can precede an invalid suffix with
        // no delimiter. PostgreSQL reports one token for the entire word.
        while start > 0 && word(bytes[start - 1]) {
            control.check()?;
            start -= 1;
        }
        while end < bytes.len() && word(bytes[end]) {
            control.check()?;
            end += 1;
        }
        let token = &input[start..end];
        if matches!(token, "true" | "false" | "null") {
            return Ok((end, unexpected_token(expected, token)));
        }
    } else {
        end = start + 1;
    }
    let end = char_boundary(input, end);
    let token = &input[start..end];
    Ok((end, format!("Token \"{token}\" is invalid.")))
}

fn char_boundary(input: &str, end: usize) -> usize {
    let mut end = end.min(input.len());
    while !input.is_char_boundary(end) {
        end += 1;
    }
    end
}

// The token reader used for a structural rejection works on a suffix.
// Translate its byte offsets exactly once, before computing character boundaries.
fn string_error(
    input: &str,
    position: JsonPosition,
    reader: &JsonReader<'_, '_>,
    origin: usize,
) -> Result<Option<(usize, String)>> {
    use JSONStringError as E;
    let end = origin + reader.position().byte_offset;
    let kind = reader.syntax_error().map(|error| error.kind);
    let description = match reader.string_error() {
        Some(E::Nul) => {
            return Err(SQLError::Diagnostic {
                sqlstate: "22P05".into(),
                message: "unsupported Unicode escape sequence".into(),
                detail: Some("\\u0000 cannot be converted to text.".into()),
                hint: None,
            }
            .with_context(context(input, position, end)));
        }
        Some(E::Control(at)) => {
            let at = origin + at;
            (
                at,
                format!(
                    "Character with value 0x{:02x} must be escaped.",
                    input.as_bytes()[at]
                ),
            )
        }
        Some(E::HexDigit(at)) => (
            char_boundary(input, origin + at + 1),
            "\"\\u\" must be followed by four hexadecimal digits.".into(),
        ),
        Some(E::Escape(at)) => {
            let at = origin + at;
            let stop = char_boundary(input, at + 1);
            (
                stop,
                format!("Escape sequence \"{}\" is invalid.", &input[at - 1..stop]),
            )
        }
        Some(E::RepeatedHighSurrogate) => (
            end,
            "Unicode high surrogate must not follow a high surrogate.".into(),
        ),
        None if matches!(
            kind,
            Some(JsonSyntaxKind::InvalidSurrogate | JsonSyntaxKind::IncompleteSurrogate)
        ) =>
        {
            let stop = reader
                .syntax_error()
                .expect("surrogate diagnostic")
                .position
                .byte_offset;
            (
                char_boundary(input, origin + stop),
                "Unicode low surrogate must follow a high surrogate.".into(),
            )
        }
        None => return Ok(None),
    };
    Ok(Some(description))
}

fn unexpected_token(expected: JsonExpected, token: &str) -> String {
    let expected = match expected {
        JsonExpected::Value => "JSON value",
        JsonExpected::End => "end of input",
        JsonExpected::ArrayValueOrEnd => "array element or \"]\"",
        JsonExpected::ArraySeparator => "\",\" or \"]\"",
        JsonExpected::ObjectKeyOrEnd => "string or \"}\"",
        JsonExpected::ObjectSeparator => "\",\" or \"}\"",
        JsonExpected::Key => "string",
        JsonExpected::Colon => "\":\"",
    };
    format!("Expected {expected}, but found \"{token}\".")
}
