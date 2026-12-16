//
// Unified Query Algebra
//
// Copyright (c) 2023-2026 Cognica, Inc.
//

//! Decode only JSON objects at the configuration and sample boundaries.
//! A delete has a key-only schema, including when a payload field is null.
use super::number::Number;
use super::{
    codec::{Identity, Reading},
    ModelControl, ModelError, ModelResult, Value,
};
use crate::model_support::Object;
use serde::{
    de::{SeqAccess, Visitor},
    Deserialize, Deserializer,
};
use uqa_core::memory::BudgetedVec;
use uqa_engine::extensions::models::ModelFormatID;

#[derive(Deserialize)]
#[serde(deny_unknown_fields)]
struct Sample<'a> {
    series_id: i64,
    timestamp_ns: i64,
    sequence: i64,
    #[serde(borrow)]
    value: &'a serde_json::value::RawValue,
    quality: Option<i64>,
}

pub(super) enum Input {
    Append(Reading),
    Delete(Identity),
}

struct Batch<'a> {
    format: ModelFormatID,
    rows: &'a mut BudgetedVec<Input>,
    remove: bool,
    control: &'a ModelControl,
    failure: &'a mut Option<ModelError>,
}
impl<'de> Visitor<'de> for Batch<'_> {
    type Value = ();
    fn expecting(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("a JSONB array of samples")
    }
    fn visit_seq<A: SeqAccess<'de>>(self, mut seq: A) -> Result<(), A::Error> {
        loop {
            let input = if self.remove {
                let Some(Object(id)) = seq.next_element::<Object<Identity>>()? else {
                    return Ok(());
                };
                Input::Delete(id)
            } else {
                let Some(Object(sample)) = seq.next_element::<Object<Sample>>()? else {
                    return Ok(());
                };
                Input::Append(Reading {
                    id: Identity {
                        series: sample.series_id,
                        time: sample.timestamp_ns,
                        sequence: sample.sequence,
                    },
                    value: Number::input(sample.value.get(), self.format, self.control).map_err(
                        |error| {
                            *self.failure = Some(error);
                            serde::de::Error::custom("invalid sample value")
                        },
                    )?,
                    quality: sample.quality,
                })
            };
            if let Err(error) = self
                .control
                .check()
                .and_then(|()| self.rows.push(input).map_err(Into::into))
            {
                *self.failure = Some(error);
                return Err(serde::de::Error::custom("stopped decoding samples"));
            }
        }
    }
}

pub(super) fn parse(
    format: ModelFormatID,
    arguments: &[Value],
    remove: bool,
    control: &ModelControl,
) -> ModelResult<BudgetedVec<Input>> {
    let [Value::JsonB(text)] = arguments else {
        return Err(ModelError::Invalid("expected JSONB samples"));
    };
    let mut rows = BudgetedVec::new(control.memory());
    let mut failure = None;
    let mut reader = serde_json::Deserializer::from_str(text);
    reader
        .deserialize_seq(Batch {
            format,
            rows: &mut rows,
            remove,
            control,
            failure: &mut failure,
        })
        .and_then(|()| reader.end())
        .map_err(|_| failure.unwrap_or(ModelError::Invalid("invalid JSONB samples")))?;
    Ok(rows)
}
