//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Structural checks shared by catalog restore and typed SQL projection.
//! Restoring a catalog precedes user type resolution. Dictionary boundaries
//! and item references can be checked directly from the stored descriptors.

use super::{
    dimensions, invalid, item_count, Input, StatisticsKind, Storage, INFO_BYTES, MAX_DIMENSIONS,
};
use crate::SQLError;

pub(super) struct Items<'a> {
    bytes: &'a [u8],
    stride: usize,
    width: usize,
    sizes: [usize; MAX_DIMENSIONS],
}

pub(super) struct Entry {
    pub positions: [Option<usize>; MAX_DIMENSIONS],
    pub frequency: f64,
    pub base_frequency: f64,
}

pub(super) struct Dictionary<'a> {
    pub oid: u32,
    pub storage: Storage,
    distinct: usize,
    aligned: usize,
    bytes: &'a [u8],
}

impl<'a> Dictionary<'a> {
    pub fn visit(
        &self,
        mut append: impl FnMut(&'a [u8]) -> Result<(), SQLError>,
    ) -> Result<(), SQLError> {
        let mut input = Input(self.bytes);
        let mut space = 0_usize;
        for _ in 0..self.distinct {
            let before = input.0.len();
            let length = if self.storage.length == -1 {
                u32::from_le_bytes(input.field()?) as usize
            } else {
                self.storage.length as usize
            };
            append(input.take(length)?)?;
            space = space
                .checked_add(self.storage.space(before - input.0.len())?)
                .ok_or_else(invalid)?;
        }
        if space != self.aligned || !input.0.is_empty() {
            return Err(invalid());
        }
        Ok(())
    }
}

impl<'a> Items<'a> {
    pub fn read(
        bytes: &'a [u8],
        mut dictionary: impl FnMut(Dictionary<'a>) -> Result<(), SQLError>,
    ) -> Result<Self, SQLError> {
        let mut input = Input(bytes);
        let count = input.count(StatisticsKind::MCV)?;
        item_count(count)?;
        let width = usize::from(u16::from_le_bytes(input.field()?));
        dimensions(width)?;
        let mut types = Input(input.take(width * size_of::<u32>())?);
        let mut descriptors = Input(input.take(width * INFO_BYTES)?);
        let mut sizes = [0; MAX_DIMENSIONS];
        for size in &mut sizes[..width] {
            let oid = u32::from_le_bytes(types.field()?);
            let distinct = u32::from_le_bytes(descriptors.field()?) as usize;
            let length = u32::from_le_bytes(descriptors.field()?) as usize;
            let aligned = u32::from_le_bytes(descriptors.field()?) as usize;
            let field_length = i32::from_le_bytes(descriptors.field()?);
            let by_value = match descriptors.field::<4>()?[0] {
                0 => false,
                1 => true,
                _ => return Err(invalid()),
            };
            let storage = Storage::from_parts(field_length, by_value)?;
            if oid == 0 || distinct > count {
                return Err(invalid());
            }
            *size = distinct;
            dictionary(Dictionary {
                oid,
                storage,
                distinct,
                aligned,
                bytes: input.take(length)?,
            })?;
        }
        let stride = 2 * size_of::<f64>() + width * (size_of::<u8>() + size_of::<u16>());
        if input.0.len() != stride * count {
            return Err(invalid());
        }
        Ok(Self {
            bytes: input.0,
            stride,
            width,
            sizes,
        })
    }

    pub fn len(&self) -> usize {
        self.bytes.len() / self.stride
    }

    pub fn get(&self, index: usize) -> Result<Entry, SQLError> {
        let mut input = Input(
            self.bytes
                .chunks_exact(self.stride)
                .nth(index)
                .ok_or_else(invalid)?,
        );
        let nulls = input.take(self.width)?;
        let frequency = f64::from_le_bytes(input.field()?);
        let base_frequency = f64::from_le_bytes(input.field()?);
        if !(0.0..=1.0).contains(&frequency) || !(0.0..=1.0).contains(&base_frequency) {
            return Err(invalid());
        }
        let mut positions = [None; MAX_DIMENSIONS];
        for (i, &null) in nulls.iter().enumerate() {
            let position = usize::from(u16::from_le_bytes(input.field()?));
            match null {
                0 if position < self.sizes[i] => positions[i] = Some(position),
                1 if position == 0 => (),
                _ => return Err(invalid()),
            }
        }
        Ok(Entry {
            positions,
            frequency,
            base_frequency,
        })
    }
}

pub(in crate::catalog::statistics) fn validate(bytes: &[u8], width: usize) -> Result<(), SQLError> {
    let items = Items::read(bytes, |dictionary| dictionary.visit(|_| Ok(())))?;
    if items.width != width {
        return Err(invalid());
    }
    for index in 0..items.len() {
        items.get(index)?;
    }
    Ok(())
}
