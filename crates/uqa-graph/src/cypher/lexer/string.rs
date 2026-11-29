//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::{LexError, Token, TokenKind};
use crate::cypher::CypherDiagnostic;

const VALID_ESCAPES: &str =
    r#"Valid escape sequences are \", \', \/, \\, \b, \f, \n, \r, \t, \uXXXX, and \UXXXXXXXX."#;
const UNICODE_FORMAT: &str = r"Unicode escape sequences must be \uXXXX or \UXXXXXXXX.";
const SURROGATE_ORDER: &str = "A low surrogate must follow a high surrogate.";
const NUL_ESCAPE: &str = "Unicode code point value 0000 is not allowed in quoted strings.";
const OUT_OF_RANGE_ESCAPE: &str =
    "Unicode escape values cannot be greater than 10FFFF, which is the maximum value of a code point.";

fn error(
    source: &str,
    token: std::ops::Range<usize>,
    sqlstate: &'static str,
    message: &str,
    detail: Option<&'static str>,
    hint: Option<&'static str>,
) -> LexError {
    LexError::StringLiteral {
        position: token.start,
        diagnostic: CypherDiagnostic {
            sqlstate,
            message: format!(
                "{message} at or near \"{}\"",
                String::from_utf8_lossy(&source.as_bytes()[token])
            ),
            detail,
            hint,
        },
    }
}

/// Read exactly four or eight ASCII hex digits. On a short escape AGE reports only the matched prefix.
fn unicode_escape(source: &str, start: usize, cursor: &mut usize) -> Result<u32, LexError> {
    let width = if source.as_bytes()[start + 1] == b'u' {
        4
    } else {
        8
    };
    *cursor = start + 2;
    let mut value = 0;
    for _ in 0..width {
        let Some(digit) = source
            .as_bytes()
            .get(*cursor)
            .and_then(|&b| char::from(b).to_digit(16))
        else {
            return Err(error(
                source,
                start..*cursor,
                "22025",
                "invalid Unicode escape sequence",
                None,
                Some(UNICODE_FORMAT),
            ));
        };
        value = (value << 4) | digit;
        *cursor += 1;
    }
    Ok(value)
}

fn surrogate_error(source: &str, token: std::ops::Range<usize>) -> LexError {
    error(
        source,
        token,
        "22025",
        "invalid Unicode surrogate pair",
        Some(SURROGATE_ORDER),
        None,
    )
}

fn unicode_character(
    source: &str,
    token: std::ops::Range<usize>,
    code: u32,
    high: &mut Option<u32>,
) -> Result<Option<char>, LexError> {
    if let Some(lead) = high.take() {
        if !(0xDC00..=0xDFFF).contains(&code) {
            return Err(surrogate_error(source, token));
        }
        let scalar = 0x1_0000 + ((lead - 0xD800) << 10) + (code - 0xDC00);
        return Ok(char::from_u32(scalar));
    }
    match code {
        0 => Err(error(
            source,
            token,
            "22025",
            "unsupported Unicode escape value",
            Some(NUL_ESCAPE),
            None,
        )),
        0xD800..=0xDBFF => {
            *high = Some(code);
            Ok(None)
        }
        0xDC00..=0xDFFF => Err(surrogate_error(source, token)),
        _ => char::from_u32(code).map(Some).ok_or_else(|| {
            error(
                source,
                token,
                "22025",
                "invalid Unicode escape value",
                Some(OUT_OF_RANGE_ESCAPE),
                None,
            )
        }),
    }
}

pub(super) fn scan_string(
    source: &str,
    start: usize,
    quote: char,
) -> Result<(Token, usize), LexError> {
    let mut value = String::new();
    let mut cursor = start + 1;
    let mut high_surrogate = None;
    while let Some(ch) = source[cursor..].chars().next() {
        let at = cursor;
        cursor += ch.len_utf8();
        let next = source[cursor..].chars().next();
        if ch == '\\' && matches!(next, Some('u' | 'U')) {
            let code = unicode_escape(source, at, &mut cursor)?;
            if let Some(character) =
                unicode_character(source, at..cursor, code, &mut high_surrogate)?
            {
                value.push(character);
            }
        } else if high_surrogate.is_some() {
            // AGE's scanner matches one byte for the character after an unpaired surrogate.
            return Err(surrogate_error(source, at..at + 1));
        } else if ch == '\\' {
            let Some(escaped) = next else { break };
            cursor += escaped.len_utf8();
            value.push(match escaped {
                '"' | '\'' | '/' | '\\' => escaped,
                'b' => '\u{8}',
                'f' => '\u{c}',
                'n' => '\n',
                'r' => '\r',
                't' => '\t',
                _ => {
                    return Err(error(
                        source,
                        at..at + 2,
                        "22025",
                        "invalid escape sequence",
                        Some(VALID_ESCAPES),
                        None,
                    ))
                }
            });
        } else if ch == quote {
            if next != Some(quote) {
                return Ok((
                    Token {
                        kind: TokenKind::String,
                        value,
                        pos: start,
                    },
                    cursor,
                ));
            }
            cursor += 1;
            value.push(quote);
        } else {
            value.push(ch);
        }
    }
    Err(error(
        source,
        start..cursor,
        "42601",
        "unterminated quoted string",
        None,
        None,
    ))
}
