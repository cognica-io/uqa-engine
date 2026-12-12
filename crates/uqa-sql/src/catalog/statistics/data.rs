//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! PostgreSQL 18's statistics datums use the host layout inside a varlena. The payload is also the binary and bytea output. Only ANALYZE constructs values.

pub mod common;
#[cfg(test)]
mod tests;
use crate::{ast::StatisticsKind, schema::statistics::MAX_DIMENSIONS, SQLError};
use std::fmt::Write;
use uqa_core::{
    memory::{Produced, ProductionControl, ProductionString, ProductionVec},
    Value,
};

// src/include/statistics/statistics.h, STATS_*_MAGIC and STATS_*_TYPE_BASIC.
const fn magic(kind: StatisticsKind) -> u32 {
    match kind {
        StatisticsKind::NDistinct => 0xa352_bfa4,
        StatisticsKind::Dependencies => 0xb454_9a2c,
        StatisticsKind::MCV => 0xe1a6_51c2,
    }
}
const BASIC: u32 = 1;

fn invalid() -> SQLError {
    SQLError::Routine {
        sqlstate: "XX001".into(),
        message: "invalid extended statistics data".into(),
    }
}

fn header(
    kind: StatisticsKind,
    count: usize,
    control: ProductionControl<'_>,
) -> Result<ProductionVec<'_, u8>, SQLError> {
    let mut bytes = ProductionVec::new(control);
    for field in [
        magic(kind),
        BASIC,
        u32::try_from(count).map_err(|_| invalid())?,
    ] {
        bytes.extend_from_slice(&field.to_le_bytes())?;
    }
    Ok(bytes)
}

/// Records of attribute numbers and estimated group counts in projection order.
pub fn ndistinct<'a>(
    items: impl ExactSizeIterator<Item = (&'a [i16], f64)>,
    control: ProductionControl<'_>,
) -> Result<Produced<Vec<u8>>, SQLError> {
    let mut bytes = header(StatisticsKind::NDistinct, items.len(), control)?;
    for (attributes, count) in items {
        let length = dimensions(attributes.len())?;
        bytes.extend_from_slice(&count.to_le_bytes())?;
        bytes.extend_from_slice(&i32::from(length).to_le_bytes())?;
        for key in attributes {
            bytes.extend_from_slice(&key.to_le_bytes())?;
        }
    }
    Ok(bytes.finish()?)
}

/// The dependent attribute is last, after its ordered determinants.
pub fn dependencies<'a>(
    items: impl ExactSizeIterator<Item = (&'a [i16], i16, f64)>,
    control: ProductionControl<'_>,
) -> Result<Produced<Vec<u8>>, SQLError> {
    let mut bytes = header(StatisticsKind::Dependencies, items.len(), control)?;
    for (keys, dependent, degree) in items {
        let length = dimensions(keys.len().saturating_add(1))?;
        bytes.extend_from_slice(&degree.to_le_bytes())?;
        bytes.extend_from_slice(&length.to_le_bytes())?;
        for key in keys.iter().chain([&dependent]) {
            bytes.extend_from_slice(&key.to_le_bytes())?;
        }
    }
    Ok(bytes.finish()?)
}

fn dimensions(length: usize) -> Result<i16, SQLError> {
    if !(2..=MAX_DIMENSIONS).contains(&length) {
        return Err(invalid());
    }
    Ok(length as i16)
}

pub(super) fn valid_header(kind: StatisticsKind, bytes: &[u8], width: usize) -> bool {
    let mut input = Input(bytes);
    let Ok(count) = input.count(kind) else {
        return false;
    };
    if count == 0 {
        return false;
    }
    match kind {
        StatisticsKind::NDistinct | StatisticsKind::Dependencies => {
            count <= input.0.len() / (size_of::<f64>() + 3 * size_of::<i16>())
        }
        StatisticsKind::MCV => input
            .field()
            .is_ok_and(|field| usize::from(u16::from_le_bytes(field)) == width),
    }
}

struct Input<'a>(&'a [u8]);

impl<'a> Input<'a> {
    fn take(&mut self, length: usize) -> Result<&'a [u8], SQLError> {
        let (value, rest) = self.0.split_at_checked(length).ok_or_else(invalid)?;
        self.0 = rest;
        Ok(value)
    }

    fn field<const N: usize>(&mut self) -> Result<[u8; N], SQLError> {
        let (field, rest) = self.0.split_first_chunk::<N>().ok_or_else(invalid)?;
        self.0 = rest;
        Ok(*field)
    }
    fn count(&mut self, kind: StatisticsKind) -> Result<usize, SQLError> {
        if u32::from_le_bytes(self.field()?) != magic(kind)
            || u32::from_le_bytes(self.field()?) != BASIC
        {
            return Err(invalid());
        }
        Ok(u32::from_le_bytes(self.field()?) as usize)
    }
    fn group(
        &mut self,
        kind: StatisticsKind,
        text: &mut ProductionString<'_>,
    ) -> Result<(), SQLError> {
        let statistic = f64::from_le_bytes(self.field()?);
        let dependency = match kind {
            StatisticsKind::Dependencies => true,
            StatisticsKind::NDistinct => false,
            StatisticsKind::MCV => return Err(invalid()),
        };
        let length = if dependency {
            u16::from_le_bytes(self.field()?) as usize
        } else {
            u32::from_le_bytes(self.field()?) as usize
        };
        dimensions(length)?;
        text.push('"')?;
        for index in 0..length {
            if index > 0 {
                text.push_str(if dependency && index + 1 == length {
                    " => "
                } else {
                    ", "
                })?;
            }
            let key = i16::from_le_bytes(self.field()?);
            let _ = write!(text, "{key}");
        }
        if dependency {
            if !(0.0..=1.0).contains(&statistic) {
                return Err(invalid());
            }
            let _ = write!(text, "\": {statistic:.6}");
        } else {
            if !statistic.is_finite() || statistic < 0.0 {
                return Err(invalid());
            }
            let _ = write!(text, "\": {}", statistic as i32);
        }
        Ok(())
    }
}

pub(crate) fn output(
    kind: StatisticsKind,
    value: &Value,
    control: &ProductionControl<'_>,
) -> Result<Produced<String>, SQLError> {
    let Value::Bytes(bytes) = value else {
        return Err(invalid());
    };
    if kind == StatisticsKind::MCV {
        return crate::expr::value_to_string_with_control(value, control);
    }
    let mut input = Input(bytes);
    let count = input.count(kind)?;
    let mut text = ProductionString::new(*control);
    text.push('{')?;
    for index in 0..count {
        control.check()?;
        if index > 0 {
            text.push_str(", ")?;
        }
        input.group(kind, &mut text)?;
    }
    if !input.0.is_empty() {
        return Err(invalid());
    }
    text.push('}')?;
    Ok(text.finish()?)
}
