//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Self-describing, wire-typed tagged record framing shared across owning backup and catalog image codecs.
//!
//! Each tagged record encodes `[field_count: u64]` followed by `field_count` fields in strictly increasing
//! `tag` order (`1..=32767`). Bit 15 of the 16-bit tag marks criticality: unknown critical fields are
//! rejected, while unknown non-critical fields are skipped cleanly in bounded chunks using their wire type.

use super::{invalid, AsyncImageInput, ImageIoError, ImageIoResult};
use crate::{
    memory::{Budgeted, BudgetedVec, MemoryError},
    value_image::{ValueImageError, ValueImageInput},
};

#[cfg(test)]
mod tests;

/// High bit of a 16-bit field tag indicating that a reader must understand the field to decode safely.
pub const CRITICAL_BIT: u16 = 0x8000;
/// Maximum numeric tag identifier (`1..=MAX_TAG_ID`).
pub const MAX_TAG_ID: u16 = 0x7FFF;
/// Maximum allowed depth of nested [`WireType::Record`] containers.
pub const MAX_RECORD_DEPTH: u8 = 4;

/// Self-describing wire representation for a tagged field payload.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
#[repr(u8)]
pub enum WireType {
    /// `[len: u64][bytes: len]` — fixed scalars, UTF-8 text, or opaque blobs.
    Bytes = 0,
    /// `[value: u64]` — compact 8-byte little-endian integer.
    U64 = 1,
    /// `[count: u64][UQAVAL01 * count]` — streamed [`crate::Value`] sequence.
    Values = 2,
    /// `[count: u64][f64 le * count]` — streamed IEEE-754 `f64` sequence.
    F64s = 3,
    /// Nested tagged record (`[field_count: u64] ...`), bounded by [`MAX_RECORD_DEPTH`].
    Record = 4,
    /// `[count: u64]([len: u64][bytes: len])*` — streamed byte-slice or UTF-8 string list.
    BytesList = 5,
}

impl WireType {
    pub fn decode(raw: u8) -> ImageIoResult<Self> {
        match raw {
            0 => Ok(Self::Bytes),
            1 => Ok(Self::U64),
            2 => Ok(Self::Values),
            3 => Ok(Self::F64s),
            4 => Ok(Self::Record),
            5 => Ok(Self::BytesList),
            _ => Err(invalid()),
        }
    }
}

/// Decoded 3-byte field header (`[tag_and_critical: u16 le][wire_type: u8]`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct FieldHeader {
    pub tag: u16,
    pub critical: bool,
    pub wire_type: WireType,
}

/// Encode a canonical 3-byte field header.
pub const fn encode_field_header(tag: u16, critical: bool, wire_type: WireType) -> [u8; 3] {
    assert!(tag >= 1 && tag <= MAX_TAG_ID);
    let raw = tag | if critical { CRITICAL_BIT } else { 0 };
    let [lo, hi] = raw.to_le_bytes();
    [lo, hi, wire_type as u8]
}

/// Stack-allocated encoder for small inline tagged headers and records without heap allocation.
#[derive(Clone, Copy)]
pub struct TaggedBuf<const N: usize> {
    bytes: [u8; N],
    len: usize,
}

impl<const N: usize> Default for TaggedBuf<N> {
    fn default() -> Self {
        Self::new()
    }
}

impl<const N: usize> TaggedBuf<N> {
    pub const fn new() -> Self {
        Self {
            bytes: [0; N],
            len: 0,
        }
    }

    pub fn as_slice(&self) -> &[u8] {
        &self.bytes[..self.len]
    }

    pub fn len(&self) -> usize {
        self.len
    }

    pub fn is_empty(&self) -> bool {
        self.len == 0
    }

    pub fn put_raw(&mut self, slice: &[u8]) {
        self.bytes[self.len..self.len + slice.len()].copy_from_slice(slice);
        self.len += slice.len();
    }

    pub fn put_count(&mut self, count: u64) {
        self.put_raw(&count.to_le_bytes());
    }

    pub fn put_header(&mut self, tag: u16, critical: bool, wire_type: WireType) {
        self.put_raw(&encode_field_header(tag, critical, wire_type));
    }

    pub fn put_u64(&mut self, tag: u16, critical: bool, value: u64) {
        self.put_header(tag, critical, WireType::U64);
        self.put_raw(&value.to_le_bytes());
    }

    pub fn put_bytes(&mut self, tag: u16, critical: bool, payload: &[u8]) {
        self.put_header(tag, critical, WireType::Bytes);
        self.put_count(payload.len() as u64);
        self.put_raw(payload);
    }

    pub fn put_bool(&mut self, tag: u16, critical: bool, value: bool) {
        self.put_bytes(tag, critical, &[u8::from(value)]);
    }

    pub fn put_u8(&mut self, tag: u16, critical: bool, value: u8) {
        self.put_bytes(tag, critical, &[value]);
    }

    pub fn put_u32(&mut self, tag: u16, critical: bool, value: u32) {
        self.put_bytes(tag, critical, &value.to_le_bytes());
    }

    pub fn put_i32(&mut self, tag: u16, critical: bool, value: i32) {
        self.put_bytes(tag, critical, &value.to_le_bytes());
    }

    pub fn put_f32(&mut self, tag: u16, critical: bool, value: f32) {
        self.put_bytes(tag, critical, &value.to_bits().to_le_bytes());
    }

    pub fn put_u128(&mut self, tag: u16, critical: bool, value: u128) {
        self.put_bytes(tag, critical, &value.to_le_bytes());
    }

    pub fn put_record_header(&mut self, tag: u16, critical: bool, field_count: u64) {
        self.put_header(tag, critical, WireType::Record);
        self.put_count(field_count);
    }

    pub fn put_values_header(&mut self, tag: u16, critical: bool, value_count: u64) {
        self.put_header(tag, critical, WireType::Values);
        self.put_count(value_count);
    }

    pub fn put_f64s_header(&mut self, tag: u16, critical: bool, count: u64) {
        self.put_header(tag, critical, WireType::F64s);
        self.put_count(count);
    }

    pub fn put_bytes_list_header(&mut self, tag: u16, critical: bool, count: u64) {
        self.put_header(tag, critical, WireType::BytesList);
        self.put_count(count);
    }
}

/// Read the next field header, enforcing nonzero strictly increasing tag order.
pub async fn read_field_header(
    input: &mut AsyncImageInput<'_>,
    previous_tag: Option<u16>,
) -> ImageIoResult<FieldHeader> {
    let raw = input.array::<3>().await?;
    let raw_tag = u16::from_le_bytes([raw[0], raw[1]]);
    let tag = raw_tag & !CRITICAL_BIT;
    let critical = (raw_tag & CRITICAL_BIT) != 0;
    if tag == 0 || previous_tag.is_some_and(|prev| tag <= prev) {
        return Err(invalid());
    }
    let wire_type = WireType::decode(raw[2])?;
    Ok(FieldHeader {
        tag,
        critical,
        wire_type,
    })
}

pub fn expect_wire(header: FieldHeader, expected: WireType) -> ImageIoResult<()> {
    if header.wire_type == expected {
        Ok(())
    } else {
        Err(invalid())
    }
}

pub async fn read_u64(input: &mut AsyncImageInput<'_>, header: FieldHeader) -> ImageIoResult<u64> {
    expect_wire(header, WireType::U64)?;
    Ok(u64::from_le_bytes(input.array().await?))
}

pub async fn read_bytes_exact<const N: usize>(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
) -> ImageIoResult<[u8; N]> {
    expect_wire(header, WireType::Bytes)?;
    let len = u64::from_le_bytes(input.array().await?);
    if len != N as u64 {
        return Err(invalid());
    }
    input.array::<N>().await
}

pub async fn read_bool(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
) -> ImageIoResult<bool> {
    match read_bytes_exact::<1>(input, header).await?[0] {
        0 => Ok(false),
        1 => Ok(true),
        _ => Err(invalid()),
    }
}

pub async fn read_u8(input: &mut AsyncImageInput<'_>, header: FieldHeader) -> ImageIoResult<u8> {
    Ok(read_bytes_exact::<1>(input, header).await?[0])
}

pub async fn read_u32(input: &mut AsyncImageInput<'_>, header: FieldHeader) -> ImageIoResult<u32> {
    Ok(u32::from_le_bytes(
        read_bytes_exact::<4>(input, header).await?,
    ))
}

pub async fn read_i32(input: &mut AsyncImageInput<'_>, header: FieldHeader) -> ImageIoResult<i32> {
    Ok(i32::from_le_bytes(
        read_bytes_exact::<4>(input, header).await?,
    ))
}

pub async fn read_f32(input: &mut AsyncImageInput<'_>, header: FieldHeader) -> ImageIoResult<f32> {
    Ok(f32::from_bits(u32::from_le_bytes(
        read_bytes_exact::<4>(input, header).await?,
    )))
}

pub async fn read_u128(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
) -> ImageIoResult<u128> {
    Ok(u128::from_le_bytes(
        read_bytes_exact::<16>(input, header).await?,
    ))
}

pub async fn read_bytes(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
) -> ImageIoResult<Budgeted<Vec<u8>>> {
    expect_wire(header, WireType::Bytes)?;
    input.bytes().await
}

pub async fn read_text(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
) -> ImageIoResult<Budgeted<String>> {
    expect_wire(header, WireType::Bytes)?;
    input.text().await
}

pub async fn read_text_list(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
) -> ImageIoResult<Budgeted<Vec<String>>> {
    expect_wire(header, WireType::BytesList)?;
    let count = input.count().await?;
    let mut list = BudgetedVec::new(input.memory);
    list.reserve(count)?;
    let mut memory = input.memory.empty_reservation();
    for _ in 0..count {
        let (item, reservation) = input.text().await?.into_parts();
        memory.absorb(reservation);
        list.push(item)?;
    }
    let (items, list_memory) = list.into_parts();
    memory.absorb(list_memory);
    Ok(Budgeted::new(items, memory))
}

fn map_value_error(error: ValueImageError) -> ImageIoError {
    match error {
        ValueImageError::Invalid(_) => ImageIoError::Invalid,
        ValueImageError::Memory(error) => ImageIoError::Memory(error),
        ValueImageError::Cancelled(error) => ImageIoError::Cancelled(error),
        ValueImageError::Io(error) => ImageIoError::Io(error),
    }
}

/// Skip an unrecognized non-critical field using its self-describing wire type, or reject if critical.
///
/// Byte-framed wire types (`Bytes`, `U64`, `F64s`, `BytesList`) and nested `Record` headers skip by byte count without allocating payload storage, while `Values` decodes and immediately drops each element via [`ValueImageInput::read_from`] (charging one value transiently against the active memory budget and retaining zero memory).
/// Nested records are validated iteratively up to [`MAX_RECORD_DEPTH`] with strictly increasing tag order.
pub async fn skip_unknown_field(
    input: &mut AsyncImageInput<'_>,
    header: FieldHeader,
    depth: u8,
) -> ImageIoResult<()> {
    if header.critical {
        return Err(invalid());
    }
    let mut stack = [(0u64, None::<u16>); MAX_RECORD_DEPTH as usize];
    let mut stack_len = 0usize;
    let mut active = Some(header.wire_type);
    loop {
        let wire_type = if let Some(wire) = active.take() {
            wire
        } else {
            while stack_len > 0 && stack[stack_len - 1].0 == 0 {
                stack_len -= 1;
            }
            if stack_len == 0 {
                return Ok(());
            }
            let frame = &mut stack[stack_len - 1];
            let nested = read_field_header(input, frame.1).await?;
            frame.1 = Some(nested.tag);
            frame.0 -= 1;
            nested.wire_type
        };
        match wire_type {
            WireType::Bytes => {
                let len = u64::from_le_bytes(input.array().await?);
                input.skip(len).await?;
            }
            WireType::U64 => {
                input.skip(8).await?;
            }
            WireType::F64s => {
                let count = u64::from_le_bytes(input.array().await?);
                let bytes = count.checked_mul(8).ok_or(MemoryError::SizeOverflow)?;
                input.skip(bytes).await?;
            }
            WireType::BytesList => {
                let count = input.count().await?;
                for _ in 0..count {
                    let len = u64::from_le_bytes(input.array().await?);
                    input.skip(len).await?;
                }
            }
            WireType::Values => {
                let count = input.count().await?;
                for _ in 0..count {
                    drop(
                        ValueImageInput::read_from(input)
                            .await
                            .map_err(map_value_error)?,
                    );
                }
            }
            WireType::Record => {
                if usize::from(depth) + stack_len >= usize::from(MAX_RECORD_DEPTH) {
                    return Err(invalid());
                }
                let count = u64::from_le_bytes(input.array().await?);
                stack[stack_len] = (count, None);
                stack_len += 1;
            }
        }
    }
}
