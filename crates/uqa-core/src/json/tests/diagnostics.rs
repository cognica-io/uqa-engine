//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

use super::*;
use crate::image_io::{ImageDecodeWindow, ImageDecoder};

fn compare(bytes: &[u8]) {
    let expected = serde_json::from_slice::<serde_json::Value>(bytes);
    let memory = MemoryBudget::new(1 << 20);
    let token = CancellationToken::new();
    let mut reader = JSONReader::from_slice(bytes, &memory, &token)
        .with_depth_limit(crate::json::SERDE_CONTAINER_LIMIT);
    let actual = loop {
        match reader.next_event() {
            Ok(Some(_)) => (),
            Ok(None) => break Ok(()),
            Err(JSONReadError::InvalidJSON) => {
                break Err(reader.syntax_error().expect("syntax cause"))
            }
            Err(error) => panic!("unexpected resource failure: {error}"),
        }
    };
    match (expected, actual) {
        (Ok(_), Ok(())) => assert!(reader.syntax_error().is_none()),
        (Err(expected), Err(actual)) => {
            assert_eq!(actual.to_string(), expected.to_string(), "{bytes:?}");
            assert_eq!(actual.position.line, expected.line());
            assert_eq!(actual.position.column, expected.column());
            assert_eq!(actual.kind.is_eof(), expected.is_eof(), "{bytes:?}");
            assert!(actual.position.byte_offset <= bytes.len());
        }
        (expected, actual) => panic!("{bytes:?}: {expected:?} != {actual:?}"),
    }
    drop(reader);
    assert_eq!(memory.used(), 0);
}

#[test]
fn grouped_markers_match_byte_order_across_word_edges_and_tails() {
    use crate::json::lexical::string_marker_offset;
    let compare = |bytes: &[u8]| {
        let expected = bytes
            .iter()
            .position(|&b| matches!(b, 0..=31 | b'"' | b'\\'));
        assert_eq!(string_marker_offset(bytes), expected, "{bytes:x?}");
    };
    let mut bytes = [b' '; 2 * size_of::<u64>()];
    for at in 0..bytes.len() - 1 {
        for pair in 0..=u16::MAX {
            bytes[at..at + 2].copy_from_slice(&pair.to_le_bytes());
            compare(&bytes);
        }
        bytes[at..at + 2].fill(b' ');
    }
    for end in 0..=bytes.len() {
        for at in 0..end {
            for byte in 0..=u8::MAX {
                bytes[at] = byte;
                compare(&bytes[..end]);
            }
            bytes[at] = b' ';
        }
    }
}

#[test]
fn string_runs_preserve_exact_token_ends_and_errors_at_input_checkpoints() {
    let interval = crate::json::lexical::CHECKPOINT_BYTES;
    for boundary in [interval, interval * 2] {
        for length in boundary - 2..=boundary + 2 {
            let mut source = vec![b'"'];
            source.resize(length, b'a');
            for suffix in [
                &b"\""[..],
                br#"\"\uD83D\uDE03""#,
                "한글\"".as_bytes(),
                b"\n\"",
                b"\x00\"",
                b"\xff\"",
                br#"\z""#,
                b"\\",
                b"",
            ] {
                source.truncate(length);
                source.extend_from_slice(suffix);
                compare(&source);
            }
        }
    }
}

#[test]
fn native_json_diagnostics_preserve_original_syntax_messages_positions_and_eof() {
    for text in [
        "",
        " ",
        "[",
        "{",
        "[1,",
        "[1,]",
        "{\"a\":1,}",
        "{bad",
        "{\"a\" 1}",
        "{\"a\":}",
        "[true false]",
        "{} x",
        "-",
        "- ",
        "01",
        "1.",
        "1.e",
        "1e",
        "1e+",
        "tr",
        "tx",
        "truex",
        "\"a",
        "\"a\\",
        "\"\\q\"",
        "\"\\u\"",
        "\"\\u0X00\"",
        "\"\\uD800\"",
        "\"\\uD800",
        "\"\\uD800\\x\"",
        "\"\\uD800\\u0000\"",
        "\"\\uDC00\"",
        "\"a\nb\"",
        "[\n  1,\n]",
        "{\n\"a\"\n1}",
    ] {
        compare(text.as_bytes());
    }
    let limit = crate::json::SERDE_CONTAINER_LIMIT;
    for depth in [limit - 1, limit, limit + 1, limit + 2] {
        compare(format!("{}0{}", "[".repeat(depth), "]".repeat(depth)).as_bytes());
    }
}

#[test]
fn native_json_diagnostics_match_truncated_mutated_and_multibyte_inputs() {
    for text in [
        r#"{"a":[null,true,false,-12.5e+4,"한🙂\uD83D\uDE03"],"empty":{}}"#,
        "{\n\"a\":\n[1,\n2],\n\"b\":\"c\"\n}",
        r#"["\u0000","\uD800\uDC00",12345678901234567890123456789]"#,
    ] {
        let bytes = text.as_bytes();
        for length in 0..=bytes.len() {
            compare(&bytes[..length]);
        }
        for index in 0..bytes.len() {
            for byte in [0, b'"', b',', 0xff, b'{', b'\n'] {
                let mut changed = bytes.to_vec();
                changed[index] = byte;
                compare(&changed);
            }
        }
    }
}

#[test]
fn native_json_diagnostics_retain_locations_across_bounded_input_without_replay() {
    struct NoRead;
    impl std::io::Read for NoRead {
        fn read(&mut self, _: &mut [u8]) -> std::io::Result<usize> {
            panic!("source reread")
        }
    }
    let text = format!("[{}\"{}\\q\"]", " \n".repeat(32768), "한🙂".repeat(32768));
    let expected = serde_json::from_str::<serde_json::Value>(&text).unwrap_err();
    let length = text.len();
    let memory = MemoryBudget::new(16384);
    let token = CancellationToken::new();
    let mut input =
        ImageDecoder::<_, JSONReadError>::new(&memory, &token, |mut reader| async move {
            let mut work = reader.input();
            let mut json = JSONReader::new(&text, work.memory, work.cancellation);
            loop {
                match json.next_event_from(&mut work).await {
                    Ok(Some(_)) => (),
                    Ok(None) => panic!("malformed escape was accepted"),
                    Err(JSONReadError::InvalidJSON) => return Ok(json.syntax_error().unwrap()),
                    Err(error) => return Err(error),
                }
            }
        })
        .unwrap();
    let mut polls = 0;
    let actual = loop {
        polls += 1;
        if let Some(result) = input
            .advance(&mut NoRead, ImageDecodeWindow { bytes: 1, steps: 1 })
            .unwrap()
        {
            break result;
        }
    };
    assert_eq!(actual.to_string(), expected.to_string());
    assert_eq!(actual.position.line, expected.line());
    assert_eq!(actual.position.column, expected.column());
    assert!(polls > length / 4096);
    drop(input);
    assert_eq!(memory.used(), 0);
}

#[test]
fn native_json_resource_failures_do_not_become_syntax_diagnostics() {
    let memory = MemoryBudget::new(0);
    let token = CancellationToken::new();
    let text = "[".repeat(32);
    let mut reader = JSONReader::new(&text, &memory, &token);
    loop {
        match reader.next_event() {
            Ok(Some(_)) => (),
            Err(JSONReadError::Memory(_)) => break,
            result => panic!("expected native admission failure: {result:?}"),
        }
    }
    assert!(reader.syntax_error().is_none());
    let mut reader = JSONReader::new("[", &memory, &token);
    token.cancel();
    assert!(matches!(
        reader.next_event(),
        Err(JSONReadError::Cancelled(_))
    ));
    assert!(reader.syntax_error().is_none());
}

#[test]
fn unicode_escape_diagnostics_preserve_byte_consumption_and_the_first_invalid_digit() {
    let control = ProductionControl::uncontrolled();
    for policy in [
        JSONStringPolicy::Unicode,
        JSONStringPolicy::PreserveEscapes,
        JSONStringPolicy::NulFreeText,
    ] {
        for text in [r#""\u\xxé""#, r#""\u0\🦀""#, r#""\u12ø""#, r#""\u120q""#] {
            let mut reader = JSONReader::with_control(text, &control).with_string_policy(policy);
            assert!(reader.next_event().is_err());
            let prefix = r#""\u"#;
            let at = text[prefix.len()..]
                .find(|ch: char| !ch.is_ascii_hexdigit())
                .unwrap();
            assert_eq!(
                reader.string_error(),
                Some(JSONStringError::HexDigit(prefix.len() + at))
            );
            assert_eq!(reader.syntax_position().0, prefix.len() + 4);
        }
    }
}

#[test]
fn string_policy_controls_only_decoding_and_nul_acceptance() {
    let control = ProductionControl::uncontrolled();
    for (input, unicode, raw, text) in [
        (r#""\u0000""#, true, true, false),
        (r#""\\u0000""#, true, true, true),
        (r#""\uD800""#, false, true, false),
        (r#""\uDC00""#, false, true, false),
        (r#""\uD800\uDC00""#, true, true, true),
        (r#""\u123x""#, false, false, false),
    ] {
        for (policy, accepted) in [
            (JSONStringPolicy::Unicode, unicode),
            (JSONStringPolicy::PreserveEscapes, raw),
            (JSONStringPolicy::NulFreeText, text),
        ] {
            let mut reader = JSONReader::with_control(input, &control).with_string_policy(policy);
            assert_eq!(reader.next_event().is_ok(), accepted, "{input} {policy:?}");
        }
    }
}
