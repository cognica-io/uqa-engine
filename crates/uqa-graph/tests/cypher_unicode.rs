//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Cypher string-literal UTF-8 fidelity. The lexer used to iterate
//! source bytes and cast each to `char`, which silently corrupted
//! every non-ASCII codepoint in a string literal. These regression
//! tests pin the proper UTF-8 round-trip.

use uqa_graph::cypher::parse_cypher;

fn parsed_string_value(query: &str) -> String {
    let q = parse_cypher(query).expect("parses");
    let dbg = format!("{q:?}");
    dbg
}

#[test]
fn single_quoted_latin_extended_round_trips() {
    let dbg = parsed_string_value("RETURN 'café' AS x");
    assert!(dbg.contains("café"), "lost UTF-8: {dbg}");
}

#[test]
fn double_quoted_cjk_round_trips() {
    let dbg = parsed_string_value("RETURN \"안녕하세요\" AS greeting");
    assert!(dbg.contains("안녕하세요"), "lost CJK: {dbg}");
}

#[test]
fn emoji_round_trips() {
    let dbg = parsed_string_value("RETURN '🚀 lift off' AS msg");
    assert!(dbg.contains("🚀 lift off"), "lost emoji: {dbg}");
}

#[test]
fn doubled_quote_inside_single_quote_still_works() {
    let dbg = parsed_string_value("RETURN 'it''s café' AS x");
    assert!(dbg.contains("it's café"), "doubled quote + UTF-8: {dbg}");
}

#[test]
fn escape_sequence_inside_utf8_string_still_works() {
    // Source has the two chars '\\' then 'n', which the lexer maps to
    // a real newline. Rust's debug formatter then escapes that newline
    // back to '\\n' for display, so the substring we look for is the
    // two-char escape — same content, different layer.
    let dbg = parsed_string_value(r"RETURN 'café\nbar' AS x");
    assert!(dbg.contains(r"café\nbar"), "escape + UTF-8: {dbg}");
}

#[test]
fn pure_ascii_strings_unchanged() {
    let dbg = parsed_string_value("RETURN 'hello world' AS x");
    assert!(dbg.contains("hello world"), "ASCII regression: {dbg}");
}

#[test]
fn age_quoted_strings_decode_controls_and_unicode_in_both_delimiters() {
    use uqa_graph::cypher::tokenize;
    for quote in ['\'', '"'] {
        for (body, value) in [
            (r#"\b\f\n\r\t\"\'\/\\"#, "\x08\x0c\n\r\t\"'/\\"),
            (r"\u0041F\u00e9\U0001F600", "AFé😀"),
            (r"\uD83D\uDE00\U0000DBFF\U0000DFFF", "😀\u{10ffff}"),
            (r"\U0000D83D\uDE00\uD83D\U0000DE00", "😀😀"),
            (r"\u0001\U0010FFFF雪", "\u{1}\u{10ffff}雪"),
            (r"\\u0041", r"\u0041"),
        ] {
            let source = format!("{quote}{body}{quote}");
            assert_eq!(tokenize(&source).unwrap()[0].value, value, "{source}");
        }
    }
}

#[test]
fn age_escape_diagnostics_identify_the_matched_token_in_every_clause() {
    use uqa_graph::cypher::{LexError, ParseError};
    let surrogate = Some("A low surrogate must follow a high surrogate.");
    let hint = Some(r"Unicode escape sequences must be \uXXXX or \UXXXXXXXX.");
    let cases = [
        (r"\q", r"\q", "invalid escape sequence", Some(r#"Valid escape sequences are \", \', \/, \\, \b, \f, \n, \r, \t, \uXXXX, and \UXXXXXXXX."#), None),
        (r"\u4X", r"\u4", "invalid Unicode escape sequence", None, hint),
        (r"\U0001234", r"\U0001234", "invalid Unicode escape sequence", None, hint),
        (r"\uD800\u1X", r"\u1", "invalid Unicode escape sequence", None, hint),
        (r"\U00000000", r"\U00000000", "unsupported Unicode escape value", Some("Unicode code point value 0000 is not allowed in quoted strings."), None),
        (r"\U00110000", r"\U00110000", "invalid Unicode escape value", Some("Unicode escape values cannot be greater than 10FFFF, which is the maximum value of a code point."), None),
        (r"\uDC00", r"\uDC00", "invalid Unicode surrogate pair", surrogate, None),
        (r"\uD800x", "x", "invalid Unicode surrogate pair", surrogate, None),
        (r"\uD800\q", r"\", "invalid Unicode surrogate pair", surrogate, None),
        (r"\uD800\U00000000", r"\U00000000", "invalid Unicode surrogate pair", surrogate, None),
        (r"\uD800\uD800", r"\uD800", "invalid Unicode surrogate pair", surrogate, None),
    ];
    let clauses = [
        ('\'', "CREATE (n {v: "),
        ('"', "WITH "),
        ('\'', "MATCH (n) WHERE n.v = "),
        ('"', "RETURN "),
    ];
    for (body, token, message, detail, expected_hint) in cases {
        for (quote, prefix) in clauses {
            let source = format!("{prefix}{quote}雪{body}{quote}");
            let Err(ParseError::Lex(LexError::StringLiteral {
                diagnostic,
                position,
            })) = parse_cypher(&source)
            else {
                panic!("expected escape diagnostic for {source}")
            };
            assert_eq!(diagnostic.sqlstate, "22025", "{source}");
            assert_eq!(
                diagnostic.message,
                format!("{message} at or near \"{token}\"")
            );
            assert_eq!(
                (diagnostic.detail, diagnostic.hint),
                (detail, expected_hint)
            );
            assert!(source[position..].starts_with(token));
        }
    }
}

#[test]
fn invalid_multibyte_escapes_render_ages_matched_byte_at_the_character_position() {
    use uqa_graph::cypher::{tokenize, LexError};
    for (source, offending, message) in [
        (
            r"'雪\é'",
            "\\",
            "invalid escape sequence at or near \"\\�\"",
        ),
        (
            r"'\uD800é'",
            "é",
            "invalid Unicode surrogate pair at or near \"�\"",
        ),
    ] {
        let Err(LexError::StringLiteral {
            diagnostic,
            position,
        }) = tokenize(source)
        else {
            panic!("expected invalid escape")
        };
        assert_eq!(diagnostic.sqlstate, "22025");
        assert_eq!(diagnostic.message, message);
        assert!(source[position..].starts_with(offending));
    }
}

#[test]
fn an_unpaired_high_surrogate_distinguishes_a_closing_quote_from_end_of_input() {
    use uqa_graph::cypher::{tokenize, LexError};
    for quote in ['\'', '"'] {
        let open = format!(r"{quote}\uD800");
        for (source, token, state, message) in [
            (
                format!("{open}{quote}"),
                quote.to_string(),
                "22025",
                "invalid Unicode surrogate pair",
            ),
            (
                open.clone(),
                open.clone(),
                "42601",
                "unterminated quoted string",
            ),
        ] {
            let Err(LexError::StringLiteral {
                diagnostic,
                position,
            }) = tokenize(&source)
            else {
                panic!("expected literal diagnostic for {source}")
            };
            assert_eq!(diagnostic.sqlstate, state);
            assert_eq!(
                diagnostic.message,
                format!("{message} at or near \"{token}\"")
            );
            assert!(source[position..].starts_with(&token));
        }
    }
}
