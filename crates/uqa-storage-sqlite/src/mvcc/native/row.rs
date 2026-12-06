//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Lossless native row payloads retain `SQLite` storage classes; decode borrows large text and binary fields from their charged record owner.

use rusqlite::types::ValueRef;
use uqa_core::memory::BudgetedVec;
use uqa_storage::mvcc::VersionResult;
use uqa_storage::read_control::StorageReadControl;

use super::invalid;

const PREFIX: &[u8] = b"UNR\x01";
const TEXT: u8 = 3;

/// Exact envelope bound for a row containing only TEXT/BLOB fields, before materializing its encoded bytes.
pub(crate) fn variable_fields_limit(lengths: &[usize]) -> VersionResult<usize> {
    u16::try_from(lengths.len()).map_err(|_| invalid("native row has too many columns"))?;
    lengths.iter().try_fold(PREFIX.len() + 2, |total, &bytes| {
        u32::try_from(bytes)
            .map_err(|_| invalid("native field exceeds the record format length"))?;
        total
            .checked_add(1 + 4)
            .and_then(|total| total.checked_add(bytes))
            .ok_or_else(|| invalid("native row length overflow"))
    })
}

/// Upper bound for a two-BLOB row before fetching it. Saturation only caps an unrepresentable upper bound at the address-space limit; each field still has the codec's u32 length limit.
pub(crate) fn binary_pair_limit(key_bytes: usize, value_bytes: usize) -> VersionResult<usize> {
    u32::try_from(key_bytes).map_err(|_| invalid("native key exceeds the record format length"))?;
    let envelope = PREFIX.len() + 2 + 2 * (1 + 4);
    Ok(envelope
        .saturating_add(key_bytes)
        .saturating_add(value_bytes.min(u32::MAX as usize)))
}

/// Exact native envelope bound for table/field text, a document ID, an optional ordinal, and one canonical BLOB. Reject impossible field lengths before fetching a value.
pub(crate) fn vector_row_limit(
    table: usize,
    field: usize,
    payload: usize,
    ordinal: bool,
) -> VersionResult<usize> {
    for bytes in [table, field, payload] {
        u32::try_from(bytes)
            .map_err(|_| invalid("native canonical field exceeds record length"))?;
    }
    let envelope = PREFIX.len() + 2 + 3 * (1 + 4) + (1 + 8) * if ordinal { 2 } else { 1 };
    [table, field, payload]
        .into_iter()
        .try_fold(envelope, |total, bytes| {
            total
                .checked_add(bytes)
                .ok_or_else(|| invalid("native canonical row length overflow"))
        })
}

pub fn encode_row(
    values: &[ValueRef<'_>],
    control: &StorageReadControl,
) -> VersionResult<BudgetedVec<u8>> {
    control.cancellation().check()?;
    let columns =
        u16::try_from(values.len()).map_err(|_| invalid("native row has too many columns"))?;
    let size = values.iter().try_fold(PREFIX.len() + 2, |total, value| {
        let (envelope, bytes) = match value {
            ValueRef::Null => (1, 0),
            ValueRef::Integer(_) | ValueRef::Real(_) => (1 + 8, 0),
            ValueRef::Text(bytes) | ValueRef::Blob(bytes) => (1 + 4, bytes.len()),
        };
        total
            .checked_add(envelope)
            .and_then(|total| total.checked_add(bytes))
            .ok_or_else(|| invalid("native row length overflow"))
    })?;
    let mut output = BudgetedVec::new(control.memory());
    output.reserve(size)?;
    output.extend_from_slice(PREFIX)?;
    output.extend_from_slice(&columns.to_be_bytes())?;
    for value in values {
        control.cancellation().check()?;
        match value {
            ValueRef::Null => output.push(0)?,
            ValueRef::Integer(value) => {
                output.push(1)?;
                output.extend_from_slice(&value.to_be_bytes())?;
            }
            ValueRef::Real(value) => {
                if value.is_nan() {
                    return Err(invalid("SQLite native rows cannot retain a NaN REAL"));
                }
                output.push(2)?;
                output.extend_from_slice(&value.to_bits().to_be_bytes())?;
            }
            ValueRef::Text(bytes) => {
                std::str::from_utf8(bytes).map_err(|_| invalid("native row text is not UTF-8"))?;
                output.push(TEXT)?;
                encode_bytes(&mut output, bytes, control)?;
            }
            ValueRef::Blob(bytes) => {
                output.push(4)?;
                encode_bytes(&mut output, bytes, control)?;
            }
        }
    }
    Ok(output)
}

fn encode_bytes(
    output: &mut BudgetedVec<u8>,
    bytes: &[u8],
    control: &StorageReadControl,
) -> VersionResult<()> {
    let length = u32::try_from(bytes.len())
        .map_err(|_| invalid("native field exceeds the record format length"))?;
    output.extend_from_slice(&length.to_be_bytes())?;
    output.reserve(bytes.len())?;
    for chunk in bytes.chunks(1024) {
        control.cancellation().check()?;
        output.extend_from_slice(chunk)?;
    }
    Ok(())
}

pub fn decode_row<'a>(
    bytes: &'a [u8],
    expected_columns: usize,
    control: &StorageReadControl,
) -> VersionResult<BudgetedVec<ValueRef<'a>>> {
    control.cancellation().check()?;
    decode_columns(bytes, expected_columns, expected_columns, control)
}

pub(super) fn decode_columns<'a>(
    bytes: &'a [u8],
    expected_columns: usize,
    minimum_columns: usize,
    control: &StorageReadControl,
) -> VersionResult<BudgetedVec<ValueRef<'a>>> {
    control.cancellation().check()?;
    let mut input = bytes;
    let columns = read_header(&mut input, expected_columns, minimum_columns)?;
    // Each column needs at least a tag; reject impossible counts before allocating descriptors.
    if columns > input.len() {
        return Err(invalid("truncated native row"));
    }
    let mut values = BudgetedVec::new(control.memory());
    values.reserve(expected_columns)?;
    for _ in 0..columns {
        control.cancellation().check()?;
        let tag = take(&mut input, 1)?[0];
        let value = match tag {
            0 => ValueRef::Null,
            1 => ValueRef::Integer(i64::from_be_bytes(take_array(&mut input)?)),
            2 => {
                let value = f64::from_bits(u64::from_be_bytes(take_array(&mut input)?));
                if value.is_nan() {
                    return Err(invalid("SQLite native rows cannot retain a NaN REAL"));
                }
                ValueRef::Real(value)
            }
            TEXT | 4 => {
                let length = u32::from_be_bytes(take_array(&mut input)?) as usize;
                let value = take(&mut input, length)?;
                if tag == TEXT {
                    std::str::from_utf8(value)
                        .map_err(|_| invalid("native row text is not UTF-8"))?;
                    ValueRef::Text(value)
                } else {
                    ValueRef::Blob(value)
                }
            }
            _ => return Err(invalid("unknown native row value tag")),
        };
        values.push(value)?;
    }
    if !input.is_empty() {
        return Err(invalid("native row has trailing bytes"));
    }
    for _ in columns..expected_columns {
        values.push(ValueRef::Null)?;
    }
    Ok(values)
}

fn read_header(
    input: &mut &[u8],
    expected_columns: usize,
    minimum_columns: usize,
) -> VersionResult<usize> {
    if take(input, PREFIX.len())? != PREFIX {
        return Err(invalid("unknown native row codec"));
    }
    let columns = usize::from(u16::from_be_bytes(take_array(input)?));
    if !(minimum_columns..=expected_columns).contains(&columns) {
        return Err(invalid("native row column count does not match its layout"));
    }
    Ok(columns)
}

/// Locate the definition through the original TEXT field lengths. Schema, relation name, kind and the materialized rows within the definition never need a whole-row buffer.
pub(super) fn view_definition_range(
    record: &mut uqa_storage::backup::RecordImageCursor,
) -> uqa_storage::backup::BackupResult<std::ops::Range<usize>> {
    text_column_range(record, super::NativeRecordFamily::Views, "definition_json")
}

pub(super) fn metadata_value_range(
    record: &mut uqa_storage::backup::RecordImageCursor,
) -> uqa_storage::backup::BackupResult<std::ops::Range<usize>> {
    text_column_range(record, super::NativeRecordFamily::Metadata, "value")
}

pub(super) fn table_columns_range(
    record: &mut uqa_storage::backup::RecordImageCursor,
) -> uqa_storage::backup::BackupResult<std::ops::Range<usize>> {
    text_column_range(record, super::NativeRecordFamily::Tables, "columns")
}

pub(super) fn table_constraints_range(
    record: &mut uqa_storage::backup::RecordImageCursor,
) -> uqa_storage::backup::BackupResult<std::ops::Range<usize>> {
    text_column_range(record, super::NativeRecordFamily::Tables, "constraints")
}

fn text_column_range(
    record: &mut uqa_storage::backup::RecordImageCursor,
    family: super::NativeRecordFamily,
    target: &str,
) -> uqa_storage::backup::BackupResult<std::ops::Range<usize>> {
    use uqa_storage::backup::BackupError;
    let length = record
        .current_unit()
        .ok_or(BackupError::Finished)?
        .decoded_bytes;
    let layout = family.layout();
    let mut header = [0; PREFIX.len() + 2];
    record.read_record_at(0, &mut header)?;
    read_header(
        &mut header.as_slice(),
        layout.columns.len(),
        layout.columns.len(),
    )?;
    let mut offset = header.len();
    for (column, nullable) in layout.columns.iter().zip(layout.nullable) {
        let mut tag = [0; 1];
        record.read_record_at(offset, &mut tag)?;
        offset += tag.len();
        if tag == [0] && *nullable {
            if *column == target {
                return Ok(offset..offset);
            }
            continue;
        }
        if tag != [TEXT] {
            return Err(invalid("native catalog text prefix requires TEXT columns").into());
        }
        let mut width = [0; 4];
        record.read_record_at(offset, &mut width)?;
        offset += width.len();
        let bytes = u32::from_be_bytes(width) as usize;
        let end = offset
            .checked_add(bytes)
            .filter(|end| *end <= length)
            .ok_or_else(|| invalid("truncated native row"))?;
        if *column == target {
            return Ok(offset..end);
        }
        offset = end;
    }
    Err(invalid("native catalog layout has no selected column").into())
}

fn take<'a>(input: &mut &'a [u8], length: usize) -> VersionResult<&'a [u8]> {
    let (head, tail) = input
        .split_at_checked(length)
        .ok_or_else(|| invalid("truncated native row"))?;
    *input = tail;
    Ok(head)
}

fn take_array<const N: usize>(input: &mut &[u8]) -> VersionResult<[u8; N]> {
    take(input, N)?
        .try_into()
        .map_err(|_| invalid("truncated native row scalar"))
}
