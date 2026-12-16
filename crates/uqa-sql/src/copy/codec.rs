//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! `PostgreSQL` COPY text and CSV stream codecs.

use super::{CopyFormat, CopyInputField, CopyOptions};
use crate::{SQLError, SQLResult};

/// Decode a complete text or CSV COPY stream into rows.
pub fn decode_copy_input(
    bytes: &[u8],
    options: &CopyOptions,
    expected_columns: &[String],
) -> Result<Vec<Vec<CopyInputField>>, SQLError> {
    let mut decoder = super::CopyDecoder::new(
        bytes,
        options,
        expected_columns,
        uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    let mut rows = Vec::new();
    while let Some(row) = decoder.read_row()? {
        rows.push(row);
    }
    Ok(rows)
}

pub(super) fn decode_record(
    record: &[u8],
    options: &CopyOptions,
    column_count: usize,
    line: usize,
) -> Result<Vec<CopyInputField>, SQLError> {
    let raw = copy_utf8(record)?;
    if column_count == 0 {
        return if raw.is_empty() {
            Ok(Vec::new())
        } else {
            Err(copy_data_error(
                "22P04",
                "extra data after last expected column",
                line,
            ))
        };
    }
    match options.format {
        CopyFormat::Text => decode_text_row(raw, options, line),
        CopyFormat::CSV => decode_csv_row(raw, options, line),
        CopyFormat::Binary => Err(SQLError::Unsupported(
            "binary COPY input requires a typed BinaryCopyDecoder".into(),
        )),
    }
}

fn decode_text_row(
    raw: &str,
    options: &CopyOptions,
    line: usize,
) -> Result<Vec<CopyInputField>, SQLError> {
    let bytes = raw.as_bytes();
    let mut fields = Vec::new();
    let mut field_start = 0usize;
    let mut index = 0usize;
    while index < bytes.len() {
        if bytes[index] == options.delimiter {
            fields.push(decode_text_input_field(
                &raw[field_start..index],
                options,
                line,
            )?);
            index += 1;
            field_start = index;
            continue;
        }
        if bytes[index] != b'\\' {
            index += 1;
            continue;
        }
        index += 1;
        if index == bytes.len() {
            break;
        }
        match bytes[index] {
            b'x' => {
                index += 1;
                for _ in 0..2 {
                    if index >= bytes.len() || hex_value(bytes[index]).is_none() {
                        break;
                    }
                    index += 1;
                }
            }
            b'0'..=b'7' => {
                index += 1;
                for _ in 0..2 {
                    if index >= bytes.len() || !(b'0'..=b'7').contains(&bytes[index]) {
                        break;
                    }
                    index += 1;
                }
            }
            _ => index += 1,
        }
    }
    fields.push(decode_text_input_field(&raw[field_start..], options, line)?);
    Ok(fields)
}

fn decode_text_input_field(
    raw: &str,
    options: &CopyOptions,
    line: usize,
) -> Result<CopyInputField, SQLError> {
    if raw == options.null {
        Ok(None)
    } else {
        decode_text_field(raw, line).map(Some)
    }
}

fn decode_text_field(raw: &str, line: usize) -> Result<String, SQLError> {
    let bytes = raw.as_bytes();
    let mut output = Vec::with_capacity(bytes.len());
    let mut index = 0;
    while index < bytes.len() {
        if bytes[index] != b'\\' {
            output.push(bytes[index]);
            index += 1;
            continue;
        }
        index += 1;
        if index == bytes.len() {
            break;
        }
        match bytes[index] {
            b'b' => output.push(0x08),
            b'f' => output.push(0x0c),
            b'n' => output.push(b'\n'),
            b'r' => output.push(b'\r'),
            b't' => output.push(b'\t'),
            b'v' => output.push(0x0b),
            b'x' => {
                let mut value = 0u8;
                let mut digits = 0usize;
                while digits < 2 && index + 1 < bytes.len() {
                    let Some(nibble) = hex_value(bytes[index + 1]) else {
                        break;
                    };
                    value = value * 16 + nibble;
                    index += 1;
                    digits += 1;
                }
                if digits == 0 {
                    output.push(b'x');
                } else {
                    output.push(value);
                }
            }
            digit @ b'0'..=b'7' => {
                let mut value = digit - b'0';
                let mut digits = 1usize;
                while digits < 3 && index + 1 < bytes.len() {
                    let next = bytes[index + 1];
                    if !(b'0'..=b'7').contains(&next) {
                        break;
                    }
                    value = value.wrapping_mul(8).wrapping_add(next - b'0');
                    index += 1;
                    digits += 1;
                }
                output.push(value);
            }
            escaped => output.push(escaped),
        }
        index += 1;
    }
    if output.contains(&0) {
        return Err(copy_encoding_error(Some(line)));
    }
    String::from_utf8(output).map_err(|_| copy_encoding_error(Some(line)))
}

fn hex_value(byte: u8) -> Option<u8> {
    match byte {
        b'0'..=b'9' => Some(byte - b'0'),
        b'a'..=b'f' => Some(byte - b'a' + 10),
        b'A'..=b'F' => Some(byte - b'A' + 10),
        _ => None,
    }
}

fn decode_csv_row(
    raw: &str,
    options: &CopyOptions,
    line: usize,
) -> Result<Vec<CopyInputField>, SQLError> {
    let mut fields = Vec::new();
    let mut field = Vec::new();
    let mut quoted = false;
    let mut in_quotes = false;
    let mut input = raw.bytes().peekable();
    while let Some(byte) = input.next() {
        if in_quotes && byte == options.escape {
            if let Some(escaped) =
                input.next_if(|&next| next == options.quote || next == options.escape)
            {
                field.push(escaped);
                continue;
            }
        }
        if byte == options.quote {
            in_quotes = !in_quotes;
            quoted = true;
        } else if !in_quotes && byte == options.delimiter {
            fields.push(csv_field(&field, quoted, options)?);
            field.clear();
            quoted = false;
        } else {
            field.push(byte);
        }
    }
    if in_quotes {
        return Err(copy_data_error(
            "22P04",
            "unterminated CSV quoted field",
            line,
        ));
    }
    fields.push(csv_field(&field, quoted, options)?);
    Ok(fields)
}

fn csv_field(
    field: &[u8],
    quoted: bool,
    options: &CopyOptions,
) -> Result<CopyInputField, SQLError> {
    let text = copy_utf8(field)?;
    if !quoted && text == options.null {
        Ok(None)
    } else {
        Ok(Some(text.to_string()))
    }
}

pub(super) fn copy_data_error(sqlstate: &str, message: impl Into<String>, line: usize) -> SQLError {
    SQLError::Routine {
        sqlstate: sqlstate.into(),
        message: format!("{}\nCONTEXT: COPY data, line {line}", message.into()),
    }
}

pub(super) fn copy_utf8(bytes: &[u8]) -> Result<&str, SQLError> {
    if bytes.contains(&0) {
        return Err(copy_encoding_error(None));
    }
    std::str::from_utf8(bytes).map_err(|_| copy_encoding_error(None))
}

fn copy_encoding_error(line: Option<usize>) -> SQLError {
    let context = line.map_or_else(String::new, |line| format!(" at line {line}"));
    SQLError::Routine {
        sqlstate: "22021".into(),
        message: format!("invalid byte sequence for encoding \"UTF8\" in COPY data{context}"),
    }
}

/// Encode one SQL result using `PostgreSQL` COPY text or CSV representation.
pub fn encode_copy_result(result: &SQLResult, options: &CopyOptions) -> Result<Vec<u8>, SQLError> {
    let mut output = Vec::new();
    super::output::write_copy_result(
        result,
        options,
        &mut output,
        None,
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    Ok(output)
}

/// Encode one SQL result while resolving catalog-backed `reg*` text output through the engine hook.
pub fn encode_copy_result_with_engine(
    result: &SQLResult,
    options: &CopyOptions,
    engine: &dyn crate::expr::EngineHook,
) -> Result<Vec<u8>, SQLError> {
    let mut output = Vec::new();
    super::output::write_copy_result(
        result,
        options,
        &mut output,
        Some(engine),
        &uqa_core::memory::ProductionControl::uncontrolled(),
    )?;
    Ok(output)
}
