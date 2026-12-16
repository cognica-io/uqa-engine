//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! The primary key and both indexes compare as unsigned byte strings.
use super::{
    layout::{EXACT, ORIGINAL, QUALITY, SAMPLES, TIMES, TOTAL, VALUES},
    number::{self, Bytes, Number},
    ModelControl, ModelError, ModelResult,
};
use crate::model_support::{ordered, word, WORD};
use uqa_engine::extensions::models::{ModelFormatID, SectionID};

pub(super) const KEY_BYTES: usize = 3 * WORD;
pub(super) const VALUE_KEY_BYTES: usize = KEY_BYTES + WORD;
pub(super) const TOTAL_KEY: &[u8] = b"";
pub(super) type Key = [u8; KEY_BYTES];
pub(super) fn value_key_width(format: ModelFormatID) -> usize {
    if format == EXACT {
        number::MAX_KEY
    } else {
        VALUE_KEY_BYTES
    }
}

pub(super) fn payload_width(format: ModelFormatID) -> usize {
    if format == EXACT {
        number::MAX_PART + WORD
    } else if format == QUALITY {
        2 * WORD
    } else {
        WORD
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, serde::Deserialize)]
#[serde(deny_unknown_fields)]
pub(super) struct Identity {
    #[serde(rename = "series_id")]
    pub series: i64,
    #[serde(rename = "timestamp_ns")]
    pub time: i64,
    pub sequence: i64,
}

fn tuple(first: i64, second: i64, third: i64) -> Key {
    let mut key = [0; KEY_BYTES];
    for (part, n) in key.chunks_exact_mut(WORD).zip([first, second, third]) {
        part.copy_from_slice(&ordered(n));
    }
    key
}

fn decode_key(bytes: &[u8]) -> ModelResult<Identity> {
    let bytes: &Key = bytes
        .try_into()
        .map_err(|_| ModelError::Corrupt("sample identity"))?;
    let signed = |bytes| word(bytes).map(crate::model_support::signed_word);
    let key = Identity {
        series: signed(&bytes[..WORD])?,
        time: signed(&bytes[WORD..2 * WORD])?,
        sequence: signed(&bytes[2 * WORD..])?,
    };
    if key.sequence < 0 {
        return Err(ModelError::Corrupt("negative sample sequence"));
    }
    Ok(key)
}

const SIGN: u64 = 1 << (u64::BITS - 1);

/// Map finite values monotonically, collapsing signed zeros only in the
/// comparison key. Payloads preserve the original binary64 sign.
pub(super) fn value_bound(value: f64) -> [u8; WORD] {
    let bits = if value == 0.0 { 0 } else { value.to_bits() };
    (if bits & SIGN == 0 { bits ^ SIGN } else { !bits }).to_be_bytes()
}

impl Identity {
    pub fn primary(self) -> Key {
        tuple(self.series, self.time, self.sequence)
    }
    pub fn time_key(self) -> Key {
        tuple(self.time, self.series, self.sequence)
    }
    pub fn value_key(self, value: &Number, control: &ModelControl) -> ModelResult<Bytes> {
        let mut key = value.order(control)?;
        number::append(&mut key, &self.primary())?;
        Ok(key)
    }
    pub fn decode(format: ModelFormatID, section: SectionID, bytes: &[u8]) -> ModelResult<Self> {
        match section {
            SAMPLES => decode_key(bytes),
            TIMES => {
                let reversed = decode_key(bytes)?;
                Ok(Self {
                    series: reversed.time,
                    time: reversed.series,
                    sequence: reversed.sequence,
                })
            }
            VALUES if format == EXACT => {
                let start = bytes
                    .len()
                    .checked_sub(KEY_BYTES)
                    .ok_or(ModelError::Corrupt("short value key"))?;
                let (index, primary) = bytes.split_at(start);
                crate::rational::order::validate(index)
                    .map_err(|_| ModelError::Corrupt("rational index order"))?;
                decode_key(primary)
            }
            VALUES => {
                let (encoded, key) = bytes
                    .split_at_checked(WORD)
                    .ok_or(ModelError::Corrupt("value index key"))?;
                let sort = u64::from_be_bytes(word(encoded)?);
                let value = f64::from_bits(if sort & SIGN == 0 { !sort } else { sort ^ SIGN });
                if !value.is_finite() || encoded != value_bound(value) {
                    return Err(ModelError::Corrupt("value index order"));
                }
                decode_key(key)
            }
            _ => Err(ModelError::Protocol("unknown sample section")),
        }
    }
}

pub(super) struct Reading {
    pub id: Identity,
    pub value: Number,
    pub quality: Option<i64>,
}

impl Reading {
    pub fn decode(
        format: ModelFormatID,
        key: &[u8],
        payload: &[u8],
        control: &ModelControl,
    ) -> ModelResult<Self> {
        let id = decode_key(key)?;
        let (value, extra) = Number::decode(format, payload, control)?;
        let quality = if extra.is_empty() {
            None
        } else if format != ORIGINAL {
            Some(i64::from_be_bytes(word(extra)?))
        } else {
            return Err(ModelError::Corrupt("unexpected quality"));
        };
        Ok(Self { id, value, quality })
    }

    pub fn payload(&self, format: ModelFormatID, control: &ModelControl) -> ModelResult<Bytes> {
        if self.id.sequence < 0 || (format == ORIGINAL && self.quality.is_some()) {
            return Err(ModelError::Invalid("invalid sequence or quality"));
        }
        let mut data = self.value.payload(format, control)?;
        if let Some(quality) = self.quality {
            number::append(&mut data, &quality.to_be_bytes())?;
        }
        Ok(data)
    }
}

pub(super) fn counter(bytes: &[u8]) -> ModelResult<i64> {
    uqa_engine::extensions::models::decode_counter(bytes)
        .map_err(|_| ModelError::Corrupt("invalid sample count"))
}

pub(super) fn validate(
    format: ModelFormatID,
    section: SectionID,
    key: &[u8],
    value: &[u8],
    control: &ModelControl,
) -> ModelResult<()> {
    match section {
        SAMPLES => Reading::decode(format, key, value, control).map(|_| ()),
        TIMES | VALUES if value.is_empty() => Identity::decode(format, section, key).map(|_| ()),
        TOTAL if key == TOTAL_KEY && counter(value)? >= 0 => Ok(()),
        _ => Err(ModelError::Corrupt("invalid index entry or counter")),
    }
}
