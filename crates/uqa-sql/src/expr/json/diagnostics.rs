//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! SQL diagnostic wording for the shared JSON reader's structural failures.

use crate::error::{Result, SQLError};
use uqa_core::{
    json::{JsonExpected, JsonPosition, JsonReadError, JsonReader, JsonSyntaxKind},
    memory::ProductionControl,
};

pub(super) fn invalid_input(
    input: &str,
    reader: &JsonReader<'_, '_>,
    control: &ProductionControl<'_>,
) -> SQLError {
    let position = reader.token_start();
    let (offset, expected) = reader.syntax_position();
    let kind = reader.syntax_error().map(|error| error.kind);
    let (end, detail) = match describe(input, position.byte_offset, offset, expected, kind, control)
    {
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
    let mut clipped = end.saturating_sub(EXCERPT_LIMIT - 1).max(line);
    while !input.is_char_boundary(clipped) {
        clipped += 1;
    }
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
    mut start: usize,
    mut end: usize,
    expected: JsonExpected,
    mut kind: Option<JsonSyntaxKind>,
    control: &ProductionControl<'_>,
) -> Result<(usize, String)> {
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
        let mut token = JsonReader::with_control(&input[start..], control);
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
                kind = token.syntax_error().map(|error| error.kind);
            }
        }
    }
    if first == b'"' {
        if let Some(description) = string_error(input, start, end, kind) {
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
    let token = &input[start..end];
    Ok((end, format!("Token \"{token}\" is invalid.")))
}

fn string_error(
    input: &str,
    start: usize,
    end: usize,
    kind: Option<JsonSyntaxKind>,
) -> Option<(usize, String)> {
    match kind? {
        JsonSyntaxKind::ControlCharacter => {
            let byte = input.as_bytes()[end - 1];
            Some((
                end - 1,
                format!("Character with value 0x{byte:02x} must be escaped."),
            ))
        }
        JsonSyntaxKind::InvalidEscape | JsonSyntaxKind::EndOfString => {
            // A JSON Unicode escape occupies six ASCII bytes. The reader
            // may stop in the middle of a multibyte invalid hex digit.
            let from = end.saturating_sub(br"\u0000".len()).max(start);
            let escape = from
                + input.as_bytes()[from..end]
                    .iter()
                    .rposition(|&byte| byte == b'\\')?;
            if input[escape..].starts_with("\\u") {
                let mut stop = escape + 2;
                for ch in input[stop..].chars().take(4) {
                    stop += ch.len_utf8();
                    if !ch.is_ascii_hexdigit() {
                        break;
                    }
                }
                if input[escape..stop].len() == br"\u0000".len()
                    && input[escape + 2..stop]
                        .bytes()
                        .all(|byte| byte.is_ascii_hexdigit())
                {
                    return None;
                }
                Some((
                    stop,
                    "\"\\u\" must be followed by four hexadecimal digits.".into(),
                ))
            } else if kind == Some(JsonSyntaxKind::InvalidEscape) {
                let stop = end + input.get(end..)?.chars().next()?.len_utf8();
                Some((
                    stop,
                    format!("Escape sequence \"{}\" is invalid.", &input[escape..stop]),
                ))
            } else {
                None
            }
        }
        _ => None,
    }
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
